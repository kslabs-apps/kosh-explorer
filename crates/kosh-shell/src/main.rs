//! `kosh-shell`: isolated, GPUI-free helper binary for foreign-DLL Windows shell operations.
//!
//! Reads ALL paths exclusively from **stdin pipe** (never command-line argv, avoiding Windows'
//! 32 KB argv limit and keeping file paths out of process lists / Event Viewer).
//! Launched strictly by sibling path next to `kosh.exe`, never via `PATH`.

#![forbid(unsafe_code)]

mod protocol;

use std::io::{self, Read, Write};

use protocol::{Request, Response};

fn main() {
    let mut input = Vec::new();
    if io::stdin().read_to_end(&mut input).is_err() {
        let _ = io::stdout().write_all(Response::Err("STDIN_ERROR").to_line().as_bytes());
        std::process::exit(1);
    }

    let resp = match protocol::parse_stdin(&input) {
        Ok(Request::Recycle(paths)) => handle_recycle(&paths),
        Ok(Request::OpenWith(path)) => handle_open_with(&path),
        Ok(Request::ContextMenu(paths)) => handle_context_menu(&paths),
        Err(code) => Response::Err(code),
    };
    let _ = io::stdout().write_all(resp.to_line().as_bytes());
    let _ = io::stdout().flush();
}

fn handle_recycle(_paths: &[String]) -> Response {
    // F11: On Windows, COM `IFileOperation::DeleteItems` with `protocol::RECYCLE_FLAGS`
    // (`FOFX_RECYCLEONDELETE | FOF_ALLOWUNDO | FOF_NO_UI`) runs here once proven on Sumit-PC VHDX.
    // Never silently permanently delete! Fail cleanly so Kosh Explorer shows its explicit prompt.
    let _ = protocol::RECYCLE_FLAGS;
    Response::Err("RECYCLE_UNAVAILABLE")
}

fn handle_open_with(_path: &str) -> Response {
    Response::Err("NOT_SUPPORTED_YET")
}

fn handle_context_menu(_paths: &[String]) -> Response {
    Response::Err("NOT_SUPPORTED_YET")
}
