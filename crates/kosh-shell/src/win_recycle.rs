//! Windows COM `IFileOperation` Recycle Bin implementation (F11).
//!
//! Uses `FOFX_RECYCLEONDELETE | FOF_ALLOWUNDO | FOF_NO_UI` so Windows NEVER silently
//! permanently deletes an item on USB/network/oversized-file refusal.
//! Isolated here so `main.rs` and `protocol.rs` stay completely free of `unsafe`.
//!
//! Compile-checked on macOS with `--target x86_64-pc-windows-msvc`; live execution awaits Sumit-PC.

use std::ffi::c_void;
use std::ptr;

use crate::protocol::{RECYCLE_FLAGS, Response};

type HResult = i32;

#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const CLSID_FILE_OPERATION: Guid = Guid {
    data1: 0x3AD0_5575,
    data2: 0x8857,
    data3: 0x4850,
    data4: [0x92, 0x77, 0x11, 0xB8, 0x5B, 0xDB, 0x8E, 0x09],
};

const IID_I_FILE_OPERATION: Guid = Guid {
    data1: 0x947A_AB5F,
    data2: 0x0A5C,
    data3: 0x4C13,
    data4: [0xB4, 0xD6, 0x4B, 0xF7, 0x83, 0x6F, 0xC9, 0xF8],
};

const IID_I_SHELL_ITEM: Guid = Guid {
    data1: 0x4382_6D1E,
    data2: 0xE718,
    data3: 0x42EE,
    data4: [0xBC, 0x55, 0xA1, 0xE2, 0x61, 0xC3, 0x7B, 0xFE],
};

const COINIT_APARTMENTTHREADED: u32 = 0x2;
const COINIT_DISABLE_OLE1DDE: u32 = 0x4;
const CLSCTX_ALL: u32 = 0x17;
const RPC_E_CHANGED_MODE: HResult = -2_147_417_850; // 0x80010106

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, co_init: u32) -> HResult;
    fn CoUninitialize();
    fn CoCreateInstance(
        rclsid: *const Guid,
        outer: *mut c_void,
        cls_context: u32,
        riid: *const Guid,
        out: *mut *mut c_void,
    ) -> HResult;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetShortPathNameW(
        lpsz_long_path: *const u16,
        lpsz_short_path: *mut u16,
        cch_buffer: u32,
    ) -> u32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn SHCreateItemFromParsingName(
        path: *const u16,
        bind_ctx: *mut c_void,
        riid: *const Guid,
        out: *mut *mut c_void,
    ) -> HResult;
}

#[repr(C)]
struct ComObj {
    vtbl: *const *const c_void,
}

struct ComInitGuard {
    should_uninit: bool,
}

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: pairs with a successful CoInitializeEx on this thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct ComPtr(*mut c_void);

impl Drop for ComPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: IUnknown::Release is vtable slot 2 on every COM interface.
            unsafe {
                let obj = &*(self.0 as *const ComObj);
                let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                    std::mem::transmute(*obj.vtbl.add(2));
                release(self.0);
            }
        }
    }
}

/// Calls `IFileOperation::DeleteItem` with `RECYCLE_FLAGS` for every requested path.
/// Never logs or echoes any path in error responses.
pub fn recycle_items(paths: &[String]) -> Response {
    if paths.is_empty() {
        return Response::Err("NO_PATHS");
    }

    // SAFETY: Standard STA COM lifetime guarded by ComInitGuard and ComPtr drops.
    unsafe {
        let init_hr = CoInitializeEx(ptr::null_mut(), COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        if init_hr < 0 && init_hr != RPC_E_CHANGED_MODE {
            return Response::Err("COM_INIT_FAILED");
        }
        let _com = ComInitGuard {
            should_uninit: init_hr >= 0,
        };

        let mut raw_op: *mut c_void = ptr::null_mut();
        let hr = CoCreateInstance(
            &CLSID_FILE_OPERATION,
            ptr::null_mut(),
            CLSCTX_ALL,
            &IID_I_FILE_OPERATION,
            &mut raw_op,
        );
        if hr < 0 || raw_op.is_null() {
            return Response::Err("COM_CREATE_FAILED");
        }
        let op = ComPtr(raw_op);
        let vtbl = (*(op.0 as *const ComObj)).vtbl;

        // IFileOperation::SetOperationFlags (slot 5)
        let set_flags: unsafe extern "system" fn(*mut c_void, u32) -> HResult =
            std::mem::transmute(*vtbl.add(5));
        if set_flags(op.0, RECYCLE_FLAGS) < 0 {
            return Response::Err("RECYCLE_FLAGS_FAILED");
        }

        // IFileOperation::DeleteItem (slot 18)
        let delete_item: unsafe extern "system" fn(
            *mut c_void,
            *mut c_void,
            *mut c_void,
        ) -> HResult = std::mem::transmute(*vtbl.add(18));

        let mut queued = 0usize;
        for p in paths {
            let clean = p
                .strip_prefix(r"\\?\UNC\")
                .map(|r| format!(r"\\{r}"))
                .or_else(|| p.strip_prefix(r"\\?\").map(str::to_string))
                .unwrap_or_else(|| p.clone());
            let mut raw_item: *mut c_void = ptr::null_mut();
            let wide: Vec<u16> = clean.encode_utf16().chain(Some(0)).collect();
            let mut ihr = SHCreateItemFromParsingName(
                wide.as_ptr(),
                ptr::null_mut(),
                &IID_I_SHELL_ITEM,
                &mut raw_item,
            );
            if (ihr < 0 || raw_item.is_null()) && p.len() > 259 {
                let ext = if p.starts_with(r"\\?\") {
                    p.clone()
                } else if let Some(rest) = clean.strip_prefix(r"\\") {
                    format!(r"\\?\UNC\{rest}")
                } else {
                    format!(r"\\?\{clean}")
                };
                let ext_w: Vec<u16> = ext.encode_utf16().chain(Some(0)).collect();
                let mut short_buf = vec![0u16; 32768];
                let n = GetShortPathNameW(ext_w.as_ptr(), short_buf.as_mut_ptr(), short_buf.len() as u32);
                if n > 0 && (n as usize) < short_buf.len() {
                    short_buf.truncate(n as usize + 1);
                    ihr = SHCreateItemFromParsingName(
                        short_buf.as_ptr(),
                        ptr::null_mut(),
                        &IID_I_SHELL_ITEM,
                        &mut raw_item,
                    );
                }
            }
            if ihr < 0 || raw_item.is_null() {
                return Response::Err("ITEM_NOT_FOUND");
            }
            let item = ComPtr(raw_item);
            if delete_item(op.0, item.0, ptr::null_mut()) < 0 {
                return Response::Err("RECYCLE_QUEUE_FAILED");
            }
            queued += 1;
        }

        // IFileOperation::PerformOperations (slot 21)
        let perform: unsafe extern "system" fn(*mut c_void) -> HResult =
            std::mem::transmute(*vtbl.add(21));
        if perform(op.0) < 0 {
            return Response::Err("RECYCLE_REFUSED");
        }

        // IFileOperation::GetAnyOperationsAborted (slot 22)
        let get_aborted: unsafe extern "system" fn(*mut c_void, *mut i32) -> HResult =
            std::mem::transmute(*vtbl.add(22));
        let mut aborted: i32 = 0;
        if get_aborted(op.0, &mut aborted) < 0 || aborted != 0 {
            return Response::Err("RECYCLE_ABORTED");
        }

        Response::Ok(queued)
    }
}
