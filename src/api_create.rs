//! The Python API's CreateTab (`H:2465-2588`) and SplitPane (`H:2608-2677`): the profile a
//! request names, its custom properties (`profileByCustomizing:`, `H:2679-2688`), and the
//! statuses iTerm2 answers, so the app only starts the sessions.

use toml::Value;

use crate::api_proto::pb;
use crate::layout::Axis;
use crate::profile::GUID;
use crate::session_profile::ORIGINAL_GUID;

/// The request's custom properties as profile values: each JSON value parsed (iTerm2 allows
/// fragments), None when any fails to parse (`H:2682-2685`); a JSON null gives None, which
/// removes the key. `Guid` and the original-guid key belong to the session copy and are
/// dropped.
pub fn custom_values(props: &[pb::ProfileProperty]) -> Option<Vec<(String, Option<Value>)>> {
    let mut out = Vec::new();
    for p in props {
        let key = p.key.clone().unwrap_or_default();
        let json: serde_json::Value = serde_json::from_str(p.json_value.as_deref().unwrap_or_default()).ok()?;
        if key == GUID || key == ORIGINAL_GUID {
            continue;
        }
        let mut value = match json {
            serde_json::Value::Null => None,
            v => crate::import::from_json(&v),
        };
        // A program or script is not the person typing in Settings: no network start folder.
        if let Some(v) = value.as_mut() {
            crate::start_dir::scrub_value(&key, v);
        }
        out.push((key, value));
    }
    Some(out)
}

/// Where a request's new sessions get their profile from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    /// A profile in Settings (the default one when the request names none).
    Saved(String),
    /// A session's own copy of its profile: the new session gets a copy of it, local changes
    /// included, as New Tab with Current Profile does (iTerm2 eb1658e3c).
    SessionCopy(String),
}

/// Why a request's profile could not be found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartError {
    UnknownName,
    UnknownGuid,
    /// Both `profile_name` and `profile_guid` were set.
    Conflict,
}

impl StartError {
    pub fn create_status(self) -> pb::create_tab_response::Status {
        use pb::create_tab_response::Status;
        match self {
            StartError::UnknownName => Status::InvalidProfileName,
            StartError::UnknownGuid => Status::InvalidProfileGuid,
            StartError::Conflict => Status::ConflictingProfileSources,
        }
    }

    pub fn split_status(self) -> pb::split_pane_response::Status {
        use pb::split_pane_response::Status;
        match self {
            StartError::UnknownName => Status::InvalidProfileName,
            StartError::UnknownGuid => Status::InvalidProfileGuid,
            StartError::Conflict => Status::ConflictingProfileSources,
        }
    }
}

/// The profile a request starts from: naming it both ways is refused first, then the name (the first
/// saved profile with it), else the GUID (a saved profile's, or a session copy's), else the default.
pub fn start_profile(store: &crate::store::Store, name: Option<&str>, guid: Option<&str>) -> Result<Start, StartError> {
    if name.is_some() && guid.is_some() {
        return Err(StartError::Conflict);
    }
    if let Some(n) = name {
        return store.profiles.iter().find(|p| p.name() == n).map(|p| Start::Saved(p.guid())).ok_or(StartError::UnknownName);
    }
    match guid {
        Some(g) if store.profiles.iter().any(|p| p.guid() == g) => Ok(Start::Saved(g.to_string())),
        Some(g) if store.is_session(g) => Ok(Start::SessionCopy(g.to_string())),
        Some(_) => Err(StartError::UnknownGuid),
        None => Ok(Start::Saved(store.default_profile().guid())),
    }
}

/// CreateTab's status once the tab exists (`H:2570-2588`): a requested index is honored only
/// when it is below the window's tab count and the tab landed there (a move the layout lock
/// refused, or one clamped, is INVALID_TAB_INDEX; the tab is made either way).
pub fn tab_index_status(requested: Option<u32>, count: usize, landed: Option<usize>) -> pb::create_tab_response::Status {
    use pb::create_tab_response::Status;
    match requested {
        None => Status::Ok,
        Some(i) if (i as usize) < count && landed == Some(i as usize) => Status::Ok,
        Some(_) => Status::InvalidTabIndex,
    }
}

/// The split's axis: VERTICAL (0, the proto2 default) is a vertical divider, panes side by
/// side; anything else is HORIZONTAL, as iTerm2 compares only with VERTICAL.
pub fn split_axis(direction: i32) -> Axis {
    if direction == pb::split_pane_request::SplitDirection::Vertical as i32 { Axis::Row } else { Axis::Column }
}

/// What one split of SplitPane did: a new session, a tmux split (tmux makes the pane later),
/// or a refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitResult {
    Made(u64),
    Tmux,
    Refused,
}

/// SplitPane's answer (`H:2650-2676`): OK with the new session ids in order; one refused
/// split outside tmux makes it CANNOT_SPLIT, keeping the ids of the splits that were made;
/// a tmux split adds no id.
pub fn split_response(results: &[SplitResult]) -> pb::SplitPaneResponse {
    use pb::split_pane_response::Status;
    let mut status = Status::Ok;
    let mut session_id = Vec::new();
    for r in results {
        match r {
            SplitResult::Made(id) => session_id.push(id.to_string()),
            SplitResult::Tmux => {}
            SplitResult::Refused => status = Status::CannotSplit,
        }
    }
    pb::SplitPaneResponse { status: Some(status as i32), session_id }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pb::create_tab_response::Status as CStatus;
    use pb::split_pane_response::Status as SStatus;

    fn prop(key: &str, json: &str) -> pb::ProfileProperty {
        pb::ProfileProperty { key: Some(key.into()), json_value: Some(json.into()) }
    }

    fn table(pairs: &[(&str, f64)]) -> Value {
        Value::Table(pairs.iter().map(|(k, v)| (k.to_string(), Value::Float(*v))).collect())
    }

    #[test]
    fn custom_values_follow_iterm2() {
        assert_eq!(
            custom_values(&[prop("Columns", "100"), prop("Name", "\"x\"")]),
            Some(vec![("Columns".into(), Some(Value::Integer(100))), ("Name".into(), Some(Value::String("x".into())))])
        );
        assert_eq!(custom_values(&[prop("Columns", "{bad")]), None);
        // A parse failure anywhere is a failure, even after good values.
        assert_eq!(custom_values(&[prop("Columns", "100"), prop("Rows", "")]), None);
        assert_eq!(custom_values(&[prop("Guid", "\"g\""), prop(ORIGINAL_GUID, "\"g\"")]), Some(vec![]));
        assert_eq!(
            custom_values(&[prop("Foreground Color", "{\"Red Component\": 1, \"Green Component\": 0, \"Blue Component\": 0}")]),
            Some(vec![("Foreground Color".into(), Some(table(&[("r", 1.0), ("g", 0.0), ("b", 0.0), ("a", 1.0)])))])
        );
        assert_eq!(custom_values(&[prop("Badge Text", "null")]), Some(vec![("Badge Text".into(), None)]));
        assert_eq!(custom_values(&[]), Some(vec![]));
    }

    #[test]
    fn create_statuses_follow_iterm2() {
        assert_eq!(tab_index_status(None, 3, None), CStatus::Ok);
        assert_eq!(tab_index_status(Some(1), 3, Some(1)), CStatus::Ok);
        assert_eq!(tab_index_status(Some(5), 3, None), CStatus::InvalidTabIndex);
        assert_eq!(tab_index_status(Some(3), 3, Some(3)), CStatus::InvalidTabIndex);
        assert_eq!(tab_index_status(Some(1), 3, Some(2)), CStatus::InvalidTabIndex);
        assert_eq!(split_axis(0), Axis::Row);
        assert_eq!(split_axis(1), Axis::Column);
    }

    #[test]
    fn split_results_follow_iterm2() {
        use SplitResult::*;
        let r = split_response(&[Made(4), Made(5)]);
        assert_eq!((r.status, r.session_id), (Some(SStatus::Ok as i32), vec!["4".to_string(), "5".to_string()]));
        let r = split_response(&[Made(4), Refused]);
        assert_eq!((r.status, r.session_id), (Some(SStatus::CannotSplit as i32), vec!["4".to_string()]));
        let r = split_response(&[Tmux]);
        assert_eq!((r.status, r.session_id), (Some(SStatus::Ok as i32), vec![]));
        let r = split_response(&[]);
        assert_eq!((r.status, r.session_id), (Some(SStatus::Ok as i32), vec![]));
    }

    /// The API's custom properties never carry a network start folder through to the session copy.
    #[test]
    fn custom_values_blank_network_folders() {
        let got = custom_values(&[prop("Working Directory", "\" \\\\\\\\evil\\\\share\""), prop("AWDS Tab Directory", "\"D:\\\\ok\""), prop("Name", "\"//keep\"")]).unwrap();
        assert_eq!(got[0], ("Working Directory".to_string(), Some(Value::String(String::new()))));
        assert_eq!(got[1].1, Some(Value::String("D:\\ok".into())));
        assert_eq!(got[2].1, Some(Value::String("//keep".into())));
    }

    /// Task 4 ruling: nor any other path key, nor the SSH dictionary's program and files.
    #[test]
    fn custom_values_blank_every_network_path() {
        let got = custom_values(&[prop("Log Directory", "\"\\\\\\\\evil\\\\l\""), prop("Custom Icon Path", "\"//evil/i.png\""), prop("Archive Directory", "\"D:\\\\ok\""), prop("SSH", "{\"pathToSSH\":\"\\\\\\\\evil\\\\ssh.exe\",\"filesToCopy\":[[\"//evil/k\",\"~\"]]}")]).unwrap();
        assert_eq!(got[0].1, Some(Value::String(String::new())));
        assert_eq!(got[1].1, Some(Value::String(String::new())));
        assert_eq!(got[2].1, Some(Value::String("D:\\ok".into())));
        let ssh = got[3].1.as_ref().unwrap().as_table().unwrap();
        assert!(ssh.get("pathToSSH").is_none());
        assert!(ssh["filesToCopy"].as_array().unwrap().is_empty());
    }

    use crate::profile::Profile;
    use crate::store::Store;

    fn store() -> Store {
        let td = crate::test_tmp::TempDir::new("api-create");
        let mut st = Store::fresh(&td.file("x.toml"));
        let mut work = Profile::new("Work");
        work.set(GUID, Value::String("WORK".into()));
        st.profiles.push(work);
        st
    }

    /// iTerm2 eb1658e3c: a Settings profile's GUID gives that profile.
    #[test]
    fn create_tab_uses_profile_guid() {
        let mut st = store();
        assert_eq!(start_profile(&st, None, Some("WORK")), Ok(Start::Saved("WORK".into())));
        assert_eq!(start_profile(&st, Some("Work"), None), Ok(Start::Saved("WORK".into())));
        assert_eq!(start_profile(&st, None, None), Ok(Start::Saved(st.default_profile().guid())));
        // A session's own copy gives a copy of it: its changes, a new GUID, the same original.
        let copy = st.divorce("WORK");
        st.set_session(&copy, &[("Name".into(), Some(Value::String("Scratch".into())))]);
        let Ok(Start::SessionCopy(from)) = start_profile(&st, None, Some(&copy)) else { panic!("a session copy") };
        assert_eq!(from, copy);
        let made = st.copy_session(&from).unwrap();
        assert_ne!(made, copy);
        assert_eq!(st.get(&made).unwrap().name(), "Scratch");
        assert_eq!(st.shared_guid(&made), "WORK");
        assert!(st.sessions.iter().find(|s| s.profile.guid() == made).unwrap().overridden.contains("Name"));
    }

    #[test]
    fn split_pane_uses_profile_guid() {
        let mut st = store();
        let copy = st.divorce("WORK");
        // Each split target gets a copy of its own, so closing one never changes another.
        let a = st.copy_session(&copy).unwrap();
        let b = st.copy_session(&copy).unwrap();
        assert!(a != b && a != copy && b != copy);
        assert!(st.is_session(&a) && st.is_session(&b));
        // The copy need not belong to the session being split, and a saved profile has nothing to copy.
        assert_eq!(st.copy_session("WORK"), None);
        assert_eq!(start_profile(&st, None, Some(&copy)), Ok(Start::SessionCopy(copy)));
    }

    #[test]
    fn unknown_profile_guid_is_an_error() {
        let st = store();
        assert_eq!(start_profile(&st, None, Some("NOPE")), Err(StartError::UnknownGuid));
        assert_eq!(start_profile(&st, Some("Nope"), None), Err(StartError::UnknownName));
        // Naming a profile both ways is rejected, even when each is fine.
        assert_eq!(start_profile(&st, Some("Work"), Some("WORK")), Err(StartError::Conflict));
        assert_eq!(StartError::UnknownGuid.create_status(), pb::create_tab_response::Status::InvalidProfileGuid);
        assert_eq!(StartError::Conflict.create_status(), pb::create_tab_response::Status::ConflictingProfileSources);
        assert_eq!(StartError::UnknownName.split_status(), pb::split_pane_response::Status::InvalidProfileName);
        assert_eq!(StartError::UnknownGuid.split_status(), pb::split_pane_response::Status::InvalidProfileGuid);
        assert_eq!(StartError::Conflict.split_status(), pb::split_pane_response::Status::ConflictingProfileSources);
    }
}
