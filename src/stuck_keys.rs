//! Decides whether the command that just finished left the kitty keyboard protocol enabled
//! behind it, so Termurion can offer to put it back (iTerm2 `iTermStuckKeyReportingDetector`,
//! issues 13015 and 13032, `1acab0d1d`).

/// Tracks whether the shell at the prompt owns the kitty key reporting mode (`CSI = flags ; 1 u`).
///
/// The verdict is recomputed at every command start (`FTCS C`) rather than latched, so it follows
/// whichever shell is at the prompt (for example, local Fish vs remote Bash over ssh).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShellOwnsMode {
    /// Whether anyone assigned the whole key reporting mode (`CSI = flags ; 1 u`) while the shell
    /// owned the terminal (since the `FTCS D` that closed the last command).
    replaced_while_shell_owns: bool,
    /// Whether the shell at the prompt manages the mode itself.
    shell_manages: bool,
    /// Set once `FTCS C` has been seen; cleared by the matching `FTCS D`.
    have_command_start: bool,
    /// Kitty key reporting flags snapshotted when `FTCS C` was processed.
    flags_at_start: u8,
}

impl ShellOwnsMode {
    /// Somebody changed the key reporting mode. Only a whole-value write (`CSI = flags ; 1 u`)
    /// clears whatever an app left behind; push, pop, merge modes (2 and 3), and alternate-screen
    /// swaps pass `false`.
    pub fn key_reporting_changed(&mut self, whole_value_replaced: bool) {
        if whole_value_replaced {
            self.replaced_while_shell_owns = true;
        }
    }

    /// Runs `f` without letting its writes count as the shell's.
    pub fn ignoring_our_own_writes<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let saved = self.replaced_while_shell_owns;
        let out = f(self);
        self.replaced_while_shell_owns = saved;
        out
    }

    /// `FTCS C`. `has_command` is false when no command actually started (so `shell_manages` is
    /// not recomputed).
    pub fn command_started(&mut self, has_command: bool, flags: u8) {
        if has_command {
            self.shell_manages = self.replaced_while_shell_owns && flags == 0;
        }
        self.have_command_start = true;
        self.flags_at_start = flags;
    }

    /// `FTCS D`. Returns true when the command that just exited appears to have left kitty key
    /// reporting enabled behind it and the shell does not manage the mode itself.
    pub fn command_ended(&mut self, flags: u8) -> bool {
        if !self.have_command_start {
            return false;
        }
        self.have_command_start = false;
        self.replaced_while_shell_owns = false;
        if flags == 0 || self.flags_at_start != 0 || self.shell_manages {
            return false;
        }
        true
    }

    /// Whether the shell at the current command start manages the mode itself.
    pub fn shell_manages(&self) -> bool {
        self.shell_manages
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managing_shell_with_late_ftcs_d_gets_no_offer() {
        let mut d = ShellOwnsMode::default();
        // Bare fish cycle: arms prompt, disarms before C, exits at D.
        d.key_reporting_changed(true);
        d.command_started(true, 0);
        assert!(d.shell_manages());
        assert!(!d.command_ended(0));

        // Late FTCS D (oh-my-posh emits D after fish already re-armed flags = 5).
        for _ in 0..4 {
            d.key_reporting_changed(true);
            d.command_started(true, 0);
            d.key_reporting_changed(true);
            assert!(!d.command_ended(5));
        }
    }

    #[test]
    fn stray_ftcs_d_does_not_reset_prompt_window_or_offer() {
        let mut d = ShellOwnsMode::default();
        d.key_reporting_changed(true);
        d.command_started(true, 0);
        assert!(!d.command_ended(0));

        // Stray D mid-prompt after shell wrote whole mode.
        d.key_reporting_changed(true);
        assert!(!d.command_ended(5), "stray D closes nothing");
        d.key_reporting_changed(true);
        d.command_started(true, 0);
        assert!(d.shell_manages(), "stray D did not clear prompt-window evidence");
        assert!(!d.command_ended(5));
    }

    #[test]
    fn writes_during_command_do_not_teach_shell_ownership() {
        let mut d = ShellOwnsMode::default();
        d.command_started(true, 0);
        assert!(!d.command_ended(0));

        // App enables and cleans up between C and D.
        d.command_started(true, 0);
        d.key_reporting_changed(true);
        d.key_reporting_changed(true);
        assert!(!d.command_ended(0));

        // Next command leaks: D cleared replaced_while_shell_owns, so offer fires.
        d.command_started(true, 0);
        assert!(!d.shell_manages());
        assert!(d.command_ended(15));
    }

    #[test]
    fn ignoring_our_own_writes_preserves_verdict() {
        let mut d = ShellOwnsMode::default();
        d.command_started(true, 0);
        assert!(d.command_ended(15));
        d.ignoring_our_own_writes(|d| d.key_reporting_changed(true));
        d.command_started(true, 0);
        assert!(!d.shell_manages());
        assert!(d.command_ended(15));
    }
}
