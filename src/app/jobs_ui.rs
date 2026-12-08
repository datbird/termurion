//! The foreground job in the window: the job variables, titles, job triggers, and
//! Automatic Profile Switching react to it.

use super::*;
use crate::jobtitle::{self, TitleParts};

impl App {
    /// The watcher saw a job change (or a snapshot error).
    pub(super) fn jobs_changed(&mut self) {
        match self.jobs.error() {
            Some(e) => self.banners.set_clearing("jobs", format!("Could not read the running programs: {e}")),
            None => self.banners.clear("jobs"),
        }
        self.tmux_forget_pids();
        let ids: Vec<PaneId> = self.panes.keys().copied().collect();
        let mut moved = Vec::new();
        for id in ids {
            let remote = self.pane_remote_job(id);
            let pid = self.panes.get(&id).and_then(|p| p.shell_pid().or_else(|| p.tmux_local_pid()));
            if pid.is_none() && remote.is_none() {
                continue;
            }
            let now = match pid {
                Some(pid) => self.jobs.job(pid),
                None => crate::proctree::ShellJob { job: None, ancestors: Vec::new(), root: None },
            };
            let Some(p) = self.panes.get_mut(&id) else { continue };
            let mut s = p.own_mut();
            if now.root.is_some() && s.shell().job_root != now.root {
                s.shell_mut().job_root = now.root.clone();
                // The shell the session reports follows its root.
                super::tab::note_changed(id);
            }
            let (job, ancestors) = pane_job(now, remote);
            if s.job_differs(&job, &ancestors) {
                s.set_job(job, ancestors);
                // The tab's title may follow the job.
                moved.push(id);
            }
        }
        for id in moved {
            super::tab::note_changed(id);
        }
        // Job Started and Job Ended triggers leave their actions as requests.
        self.take_requests();
        self.run_automatic_profile_switching();
        self.claude_jobs_changed();
        self.redraw();
    }

    /// The remote foreground job of `pane`: its own conductor's, or for a remote framer peer
    /// pane, its host conductor's subtree for its `remote_pid`.
    fn pane_remote_job(&self, pane: PaneId) -> Option<(Option<crate::proctree::Job>, Vec<String>)> {
        let p = self.panes.get(&pane)?;
        if let Some(r) = p.remote_job() {
            return Some(r);
        }
        let fp = p.framer_pane_io()?;
        let rpid = fp.remote_pid.get()?;
        let host = self.panes.get(&fp.host_pane)?;
        let c = host.conductor.as_deref()?.find_by_guid(&fp.conductor_guid)?;
        c.remote_job_for(rpid)
    }

    /// The Title Function's unique id when the session's Title Components is exactly Custom
    /// (`PS:22680-22692`): None when it is not Custom, Some(None) with no Title Function.
    pub(super) fn title_provider_id(&self, pane: PaneId) -> Option<Option<String>> {
        let profile = self.store.get(&self.panes.get(&pane)?.profile)?;
        (profile.int("Title Components") == i64::from(jobtitle::CUSTOM)).then(|| jobtitle::title_function(profile.get("Title Function").as_ref()).map(|(_, id)| id))
    }

    /// A session's title from its profile's Title Components; with Custom alone, its title
    /// provider's (`SNC:98-170`): "" with no Title Function, the last value evaluated for its
    /// unique id (`script_titles`; kept when the provider goes, until the next evaluation
    /// shows the ellipsis), else the ellipsis while no registered provider has the unique id.
    pub(super) fn session_title(&self, pane: PaneId) -> String {
        let provider = self.title_provider_id(pane);
        if let Some(provider) = &provider {
            let base = match provider {
                None => String::new(),
                Some(id) => match self.script_titles.get(&pane).filter(|t| t.unique_id == *id && !t.deps.is_empty()) {
                    Some(t) => t.value.clone(),
                    None if !self.api_fns.has_title_provider(id) => crate::script_eval::TITLE_UNREGISTERED.to_string(),
                    None => String::new(),
                },
            };
            // A tmux client session with a custom title wears the tmux title prefix (`SNC:368-387`).
            let prefixed = self.tmux_window_name_of(pane).and_then(|name| jobtitle::tmux_session_title(&self.globals.string("TmuxTitlePrefix"), Some(provider.as_deref()), &base, &name));
            return prefixed.unwrap_or(base);
        }
        let Some(p) = self.panes.get(&pane) else { return "Shell".into() };
        let s = p.own();
        let profile = self.store.get(&p.profile);
        let components = profile.map_or(jobtitle::JOB as i64, |pr| pr.int("Title Components")).clamp(0, u32::MAX as i64) as u32;
        use alacritty_terminal::grid::Dimensions;
        let grid = s.term().grid();
        let mut parts = TitleParts {
            explicit: s.title().map(str::to_string),
            profile: profile.map(|pr| pr.name()).unwrap_or_default(),
            job: s.shell().job.as_ref().map(|j| j.title.clone()).unwrap_or_default(),
            cmdline: s.shell().job.as_ref().map(|j| j.cmdline.clone()).unwrap_or_default(),
            user: s.shell().user.clone().unwrap_or_default(),
            host: s.shell().host.clone().unwrap_or_default(),
            path: s.shell().cwd.clone().unwrap_or_default(),
            home: crate::platform::paths::home_dir().map(|h| h.to_string_lossy().into_owned()).unwrap_or_default(),
            size: (grid.columns(), grid.screen_lines()),
            tmux_pane_title: String::new(),
        };
        // A tmux pane: what tmux's monitors report (the job is the command's name).
        if let Some(io) = p.tmux_io() {
            let info = io.info.borrow();
            parts.tmux_pane_title = info.title.clone();
            // The process tree of a local server's pane names the job; tmux's name is the fallback.
            if !info.job.is_empty() && s.shell().job.is_none() {
                parts.job = info.job.clone();
                parts.cmdline = info.job.clone();
            }
            if parts.path.is_empty() {
                parts.path = info.cwd.clone();
                parts.home.clear();
            }
        }
        let built = jobtitle::title(components, &parts);
        // A tmux client session wears the tmux title prefix and its window's name, not the built-in
        // components (`SNC:381-382`); the gateway and the tab label paths keep their own titles.
        match self.tmux_window_name_of(pane) {
            Some(name) => jobtitle::tmux_session_title(&self.globals.string("TmuxTitlePrefix"), None, &built, &name).unwrap_or(built),
            None => built,
        }
    }

    /// The window's title: a program's own window title as it is, else the session title.
    pub(super) fn window_title(&self, pane: PaneId) -> String {
        if let Some(t) = self.tmux_titles(pane) {
            return t;
        }
        match self.panes.get(&pane).and_then(|p| p.own().title().map(str::to_string)) {
            Some(t) => t,
            None => self.session_title(pane),
        }
    }
}

/// The job and ancestors a session shows: a framing session's remote list wins over the
/// local watcher's (which would name ssh.exe); with none the local one stays (`PS:25574-25581`).
fn pane_job(local: crate::proctree::ShellJob, remote: Option<(Option<crate::proctree::Job>, Vec<String>)>) -> (Option<crate::proctree::Job>, Vec<String>) {
    match remote {
        Some(remote) => remote,
        None => (local.job, local.ancestors),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proctree::ShellJob;
    use crate::proctree::Job;

    fn job(name: &str, pid: u32) -> Job {
        Job { name: name.into(), title: name.into(), cmdline: name.into(), pid }
    }

    /// No App harness exists: the built-in branch of `session_title` routes a tmux pane through
    /// `tmux_session_title(.., None, ..)`; `tmux_tab_label` and the gateway are not touched here.
    #[test]
    fn built_in_session_title_wears_the_tmux_prefix() {
        let src = include_str!("jobs_ui.rs");
        let body = src.split("#[cfg(test)]").next().unwrap();
        assert!(body.contains("jobtitle::tmux_session_title(&self.globals.string(\"TmuxTitlePrefix\"), None, &built, &name)"));
        assert!(!body.contains("tmux_tab_label"));
    }

    #[test]
    fn remote_jobs_follow_iterm2() {
        let local = || ShellJob { job: Some(job("ssh", 5)), ancestors: vec!["ssh".into()], root: Some("pwsh".into()) };
        let (j, a) = pane_job(local(), Some((Some(job("vim", 200)), vec!["vim".into()])));
        assert_eq!((j, a), (Some(job("vim", 200)), vec!["vim".to_string()]), "the remote value wins");
        // A remote list with no job is still the remote's answer: ssh.exe is not the job.
        let (j, a) = pane_job(local(), Some((None, Vec::new())));
        assert_eq!((j, a), (None, Vec::new()));
        let (j, a) = pane_job(local(), None);
        assert_eq!((j, a), (Some(job("ssh", 5)), vec!["ssh".to_string()]), "no remote list keeps the local one");
    }

    /// `5e01d4fae` + `951bb2f5c`: Toolbelt Jobs and Session Jobs both show a local tmux server's
    /// pane processes via `tmux_local_pid()` (including over a vouched local SSH Integration
    /// connection such as `it2ssh 127.0.0.1`), register/forget `self.jobs` on arrival/exit, and
    /// never treat a remote tmux server's `pane_pid` as a local PID.
    #[test]
    fn jobs_shows_a_local_tmux_servers_pane_processes() {
        let local_tmux = crate::pane::Pane::tmux(10, 1, 0, 80, 24);
        assert_eq!(local_tmux.shell_pid(), None);
        assert_eq!(local_tmux.tmux_local_pid(), None);
        local_tmux.tmux_io().unwrap().local_pid.set(Some(0));
        assert_eq!(local_tmux.tmux_local_pid(), None, "pid 0 is never a local process");
        local_tmux.tmux_io().unwrap().local_pid.set(Some(4242));
        assert_eq!(local_tmux.tmux_local_pid(), Some(4242));
        local_tmux.tmux_io().unwrap().end();
        assert_eq!(local_tmux.tmux_local_pid(), None, "ended pane drops its local pid");

        let tb_raw = include_str!("toolbelt_more_ui.rs").replace("\r\n", "\n");
        let tb = tb_raw.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        let jobs_shell = tb.split("fn jobs_shell(&self)").nth(1).unwrap().split("\n    }").next().unwrap();
        assert!(jobs_shell.contains("tmux_local_pid()"), "Toolbelt Jobs must read tmux_local_pid(): {jobs_shell}");
        let tick_jobs = tb.split("pub(super) fn tick_jobs_tool(").nth(1).unwrap().split("\n    }").next().unwrap();
        assert!(tick_jobs.contains("self.jobs_want("), "tick_jobs_tool follows root pid updates: {tick_jobs}");

        let tabs_raw = include_str!("tmux_tabs_ui.rs").replace("\r\n", "\n");
        let tabs = tabs_raw.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        let pane_pid = tabs.split("Action::PanePid { pane, pid } => {").nth(1).unwrap().split("Action::PaneInfo").next().unwrap();
        assert!(pane_pid.contains("t.ctl.server_local"), "must verify tmux gateway is local before watching");
        assert!(pane_pid.contains("self.jobs.watch(pid)"));
        assert!(pane_pid.contains("self.jobs_want(true)"));

        let tmux_ui_raw = include_str!("tmux_ui.rs").replace("\r\n", "\n");
        let tmux_ui = tmux_ui_raw.split("\n#[cfg(test)]\nmod tests").next().unwrap();
        assert!(tmux_ui.contains("server_local_with(local_ssh"), "local SSH Integration tmux servers recognize local processes");

        let mod_rs = include_str!("mod.rs");
        assert!(mod_rs.contains("self.tmux_pids.remove(&id)"), "closing a pane forgets its tmux pid immediately");
    }
}
