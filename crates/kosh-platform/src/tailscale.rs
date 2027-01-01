//! Optional read-only Tailscale peer picker adapter (`Spec 84`).
//!
//! - Off by default: when `enabled == false`, returns immediately with zero subprocess spawn (D118).
//! - Read-only: only runs `tailscale status --json`.
//! - Fails gracefully to an empty list when `tailscale` is absent or not signed in.
//! - NEVER logs raw IPs, paths, or stderr contents.

use std::process::{Command, Stdio};

use kosh_core::tailscale::{TailscalePeer, parse_tailscale_status_json};

/// Lists redacted Tailscale peers when explicitly opted in via Settings.
pub fn list_tailscale_peers(enabled: bool) -> Vec<TailscalePeer> {
    if !enabled {
        return Vec::new();
    }
    let output = Command::new("tailscale")
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let Ok(raw) = String::from_utf8(output.stdout) else {
        return Vec::new();
    };
    parse_tailscale_status_json(&raw).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_picker_returns_empty_without_running_tailscale() {
        assert!(list_tailscale_peers(false).is_empty());
    }
}
