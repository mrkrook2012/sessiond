mod input;
mod keys;
mod session_list;
mod ui;

use std::path::PathBuf;

use sessiond::frontend::state::AppState;
use sessiond::ids::{Guid, SessionId, TerminalId, WindowId};
use sessiond::ipc::protocol::{SessionInfo, SysdData, WindowInfo};

/// A session called `name` with `windows` windows. Ids are derived from `n`, so sessions
/// made with different `n` never share any.
pub fn session(n: u128, name: &str, windows: u128, sysd: Option<SysdData>) -> SessionInfo {
    let windows_info = (0..windows)
        .map(|w| {
            let id = n * 100 + w + 1;
            WindowInfo::new(WindowId(Guid::from_u128(id)), TerminalId(Guid::from_u128(id)))
        })
        .collect();
    SessionInfo::new(SessionId(Guid::from_u128(n)), name.to_owned(), windows_info, sysd)
}

pub fn service(n: u128, name: &str, running: bool, enabled: bool) -> SessionInfo {
    let windows = if running { 1 } else { 0 };
    session(n, name, windows, Some(SysdData { running, enabled }))
}

/// A TUI on the session list, showing `sessions`.
pub fn list_state(sessions: Vec<SessionInfo>) -> AppState {
    let mut st = AppState::new((24, 80), false, PathBuf::from("/export"));
    st.apply_session_list(sessions);
    st
}

/// A TUI inside `session`.
pub fn terminal_state(session: SessionInfo) -> AppState {
    let mut st = list_state(vec![session.clone()]);
    st.apply_session_info(session);
    st
}
