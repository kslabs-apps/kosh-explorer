//! Stdin pipe protocol for `kosh-shell` (NEVER command-line argv!).
//!
//! Format: NUL-separated UTF-8 frames sent over stdin:
//!   `<op>\0<path1>\0<path2>\0...\0\0`
//! Response: single line on stdout: `OK <count>` or `ERR <FIXED_CODE>`.
//! No file paths are ever logged or echoed in errors.

/// Windows `IFileOperation` flags enforcing F11 (NEVER silently permanently delete!).
pub const FOF_ALLOWUNDO: u32 = 0x0040;
pub const FOF_NOCONFIRMATION: u32 = 0x0010;
pub const FOF_NOERRORUI: u32 = 0x0400;
pub const FOF_SILENT: u32 = 0x0004;
pub const FOF_NO_UI: u32 = FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI;
/// CRITICAL (F11): Windows fails cleanly instead of permanently deleting on USB/network/oversized files.
pub const FOFX_RECYCLEONDELETE: u32 = 0x0008_0000;
/// Combined flags required for every Recycle Bin delete operation.
pub const RECYCLE_FLAGS: u32 = FOFX_RECYCLEONDELETE | FOF_ALLOWUNDO | FOF_NO_UI;

/// Default timeout limits enforced by the parent `kosh-explorer` process.
#[allow(dead_code)]
pub const RECYCLE_TIMEOUT_SECS: u64 = 60;
#[allow(dead_code)]
pub const CONTEXT_MENU_TIMEOUT_SECS: u64 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Recycle(Vec<String>),
    OpenWith(String),
    ContextMenu(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Response {
    #[allow(dead_code)]
    Ok(usize),
    Err(&'static str),
}

impl Response {
    pub fn to_line(&self) -> String {
        match self {
            Response::Ok(n) => format!("OK {n}\n"),
            Response::Err(code) => format!("ERR {code}\n"),
        }
    }
}

/// Parses a NUL-delimited request read from stdin. Never reads `std::env::args`.
pub fn parse_stdin(bytes: &[u8]) -> Result<Request, &'static str> {
    if bytes.is_empty() {
        return Err("EMPTY_REQUEST");
    }
    let mut parts = bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| std::str::from_utf8(s).map(str::to_owned));
    let Some(Ok(op)) = parts.next() else {
        return Err("BAD_UTF8");
    };
    let mut paths = Vec::new();
    for p in parts {
        paths.push(p.map_err(|_| "BAD_UTF8")?);
    }
    if paths.is_empty() {
        return Err("NO_PATHS");
    }
    match op.as_str() {
        "recycle" => Ok(Request::Recycle(paths)),
        "open-with" => {
            if paths.len() != 1 {
                return Err("BAD_ARG_COUNT");
            }
            Ok(Request::OpenWith(paths.into_iter().next().unwrap()))
        }
        "context-menu" => Ok(Request::ContextMenu(paths)),
        _ => Err("UNKNOWN_OP"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f11_recycle_flags_include_recycle_on_delete() {
        assert_ne!(RECYCLE_FLAGS & FOFX_RECYCLEONDELETE, 0);
        assert_ne!(RECYCLE_FLAGS & FOF_ALLOWUNDO, 0);
        assert_eq!(RECYCLE_FLAGS & FOF_NO_UI, FOF_NO_UI);
    }

    #[test]
    fn parses_nul_delimited_stdin_protocol() {
        let req = parse_stdin(b"recycle\0C:\\a.txt\0C:\\b.txt\0\0").unwrap();
        assert_eq!(req, Request::Recycle(vec![r"C:\a.txt".into(), r"C:\b.txt".into()]));

        let ow = parse_stdin(b"open-with\0C:\\photo.jpg\0").unwrap();
        assert_eq!(ow, Request::OpenWith(r"C:\photo.jpg".into()));

        assert_eq!(parse_stdin(b"recycle\0"), Err("NO_PATHS"));
        assert_eq!(parse_stdin(b"rm-rf\0C:\\x\0"), Err("UNKNOWN_OP"));
        assert_eq!(Response::Err("RECYCLE_UNAVAILABLE").to_line(), "ERR RECYCLE_UNAVAILABLE\n");
    }
}
