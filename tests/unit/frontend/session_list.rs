use sessiond::frontend::session_list::{new_session, reselect, service_action_for_key, sort_sessions};
use sessiond::ipc::protocol::SysdAction;

use super::{service, session};

#[test]
fn service_keys_depend_on_state() {
    let running = service(1, "web", true, false);
    assert_eq!(service_action_for_key(&running, 's'), Some(SysdAction::Stop));
    assert_eq!(service_action_for_key(&running, 'R'), Some(SysdAction::Restart));
    assert_eq!(service_action_for_key(&running, 'a'), Some(SysdAction::Enable));

    let stopped = service(2, "db", false, true);
    assert_eq!(service_action_for_key(&stopped, 's'), Some(SysdAction::Start));
    assert_eq!(service_action_for_key(&stopped, 'R'), None);
    assert_eq!(service_action_for_key(&stopped, 'a'), Some(SysdAction::Disable));

    assert_eq!(service_action_for_key(&session(3, "plain", 1, None), 's'), None);
}

#[test]
fn sorting_ignores_case_and_reselect_follows_the_session() {
    let mut sessions = vec![session(1, "b", 1, None), session(2, "A", 1, None), session(3, "c", 1, None)];
    sort_sessions(&mut sessions);
    let names: Vec<_> = sessions.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["A", "b", "c"]);

    let b = sessions[1].id;
    assert_eq!(reselect(&sessions, Some(b), 0), 1);
    // Gone: same position, clamped.
    assert_eq!(reselect(&sessions[..2], Some(sessions[2].id), 2), 1);
    assert_eq!(reselect(&[], None, 5), 0);
}

#[test]
fn new_session_is_the_one_not_there_before() {
    let before = [session(1, "a", 1, None).id];
    let after = [session(1, "a", 1, None), session(2, "b", 1, None)];
    assert_eq!(new_session(&before, &after), Some(after[1].id));
    assert_eq!(new_session(&before, &after[..1]), None);
}
