use terminal_core::SessionId;

use crate::shell::model::PaneId;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[allow(dead_code)]
pub enum AppCommand {
    NewTab,
    SplitRight,
    SplitDown,
    ClosePane,
    CloseTab,
    NextTab,
    PreviousTab,
    FocusNextPane,
    FocusPreviousPane,
    FocusPane(Direction),
    ResizePane(Direction, ResizeStep),
    Paste,
    OpenSessionSwitcher,
    AttachSession(SessionId),
    DetachSession(PaneId),
    TerminateSession(SessionId),
    CancelOverlay,
    ConfirmTerminate(SessionId),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ResizeStep {
    Small,
}

impl ResizeStep {
    #[must_use]
    pub const fn ratio_delta(self) -> f32 {
        match self {
            Self::Small => 0.05,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ModifierSet {
    pub control: bool,
    pub shift: bool,
    pub alt: bool,
    pub platform: bool,
    pub function: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeySample {
    pub key: String,
    pub modifiers: ModifierSet,
    pub held: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CommandAvailability {
    pub has_active_tab: bool,
    pub has_multiple_tabs: bool,
    pub has_active_pane: bool,
    pub has_multiple_panes: bool,
}

pub struct CommandRouter;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RepeatPolicy {
    Never,
    Allowed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Availability {
    Always,
    ActiveTab,
    MultipleTabs,
    MultiplePanes,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommandMetadata {
    pub label: &'static str,
    pub shortcut: &'static str,
    pub availability: Availability,
    pub repeat: RepeatPolicy,
}

impl CommandRouter {
    pub fn command_for_key(
        sample: &KeySample,
        availability: CommandAvailability,
    ) -> Option<AppCommand> {
        let command = Self::matching_command(sample, availability)?;
        let metadata = command_metadata(command);
        if sample.held && metadata.repeat == RepeatPolicy::Never {
            None
        } else {
            Some(command)
        }
    }

    pub fn release_is_consumed(key: &str) -> bool {
        matches!(
            key.to_ascii_lowercase().as_str(),
            "t" | "e" | "o" | "w" | "pagedown" | "pageup" | "]" | "[" | "v" | " " | "space"
        )
    }

    pub(crate) fn matching_command(
        sample: &KeySample,
        availability: CommandAvailability,
    ) -> Option<AppCommand> {
        let key = sample.key.to_ascii_lowercase();
        let exact = |control, shift, alt, platform, function| {
            sample.modifiers
                == ModifierSet {
                    control,
                    shift,
                    alt,
                    platform,
                    function,
                }
        };
        let command = if exact(true, true, false, false, false) && key == "t" {
            Some(AppCommand::NewTab)
        } else if exact(true, true, false, false, false) && key == "e" {
            Some(AppCommand::SplitRight)
        } else if exact(true, true, false, false, false) && key == "o" {
            Some(AppCommand::SplitDown)
        } else if exact(true, true, false, false, false) && key == "w" {
            Some(AppCommand::ClosePane)
        } else if exact(true, false, false, false, false) && key == "pagedown" {
            Some(AppCommand::NextTab)
        } else if exact(true, false, false, false, false) && key == "pageup" {
            Some(AppCommand::PreviousTab)
        } else if exact(true, true, false, false, false) && key == "]" {
            Some(AppCommand::FocusNextPane)
        } else if exact(true, true, false, false, false) && key == "[" {
            Some(AppCommand::FocusPreviousPane)
        } else if exact(true, true, false, false, false) && key == "v" {
            Some(AppCommand::Paste)
        } else if exact(true, true, false, false, false) && (key == " " || key == "space") {
            Some(AppCommand::OpenSessionSwitcher)
        } else {
            None
        }?;
        let metadata = command_metadata(command);
        let available = match metadata.availability {
            Availability::Always => true,
            Availability::ActiveTab => availability.has_active_tab,
            Availability::MultipleTabs => availability.has_multiple_tabs,
            Availability::MultiplePanes => availability.has_multiple_panes,
        };
        available.then_some(command)
    }
}

#[must_use]
pub fn command_metadata(command: AppCommand) -> CommandMetadata {
    match command {
        AppCommand::NewTab => CommandMetadata {
            label: "New Terminal",
            shortcut: "Ctrl+Shift+T",
            availability: Availability::Always,
            repeat: RepeatPolicy::Never,
        },
        AppCommand::SplitRight => CommandMetadata {
            label: "Split Right",
            shortcut: "Ctrl+Shift+E",
            availability: Availability::ActiveTab,
            repeat: RepeatPolicy::Never,
        },
        AppCommand::SplitDown => CommandMetadata {
            label: "Split Down",
            shortcut: "Ctrl+Shift+O",
            availability: Availability::ActiveTab,
            repeat: RepeatPolicy::Never,
        },
        AppCommand::ClosePane => CommandMetadata {
            label: "Close Pane",
            shortcut: "Ctrl+Shift+W",
            availability: Availability::ActiveTab,
            repeat: RepeatPolicy::Never,
        },
        AppCommand::CloseTab => CommandMetadata {
            label: "Close Tab",
            shortcut: "tab button / targeted action",
            availability: Availability::ActiveTab,
            repeat: RepeatPolicy::Never,
        },
        AppCommand::NextTab => CommandMetadata {
            label: "Next Tab",
            shortcut: "Ctrl+PageDown",
            availability: Availability::MultipleTabs,
            repeat: RepeatPolicy::Allowed,
        },
        AppCommand::PreviousTab => CommandMetadata {
            label: "Previous Tab",
            shortcut: "Ctrl+PageUp",
            availability: Availability::MultipleTabs,
            repeat: RepeatPolicy::Allowed,
        },
        AppCommand::FocusNextPane => CommandMetadata {
            label: "Focus Next Pane",
            shortcut: "Ctrl+Shift+]",
            availability: Availability::MultiplePanes,
            repeat: RepeatPolicy::Allowed,
        },
        AppCommand::FocusPreviousPane => CommandMetadata {
            label: "Focus Previous Pane",
            shortcut: "Ctrl+Shift+[",
            availability: Availability::MultiplePanes,
            repeat: RepeatPolicy::Allowed,
        },
        AppCommand::FocusPane(_) => CommandMetadata {
            label: "Focus Pane",
            shortcut: "command-only",
            availability: Availability::ActiveTab,
            repeat: RepeatPolicy::Never,
        },
        AppCommand::ResizePane(_, _) => CommandMetadata {
            label: "Resize Pane",
            shortcut: "command-only",
            availability: Availability::ActiveTab,
            repeat: RepeatPolicy::Never,
        },
        AppCommand::Paste => CommandMetadata {
            label: "Paste",
            shortcut: "Ctrl+Shift+V",
            availability: Availability::ActiveTab,
            repeat: RepeatPolicy::Never,
        },
        AppCommand::OpenSessionSwitcher => CommandMetadata {
            label: "Open Sessions",
            shortcut: "Ctrl+Shift+Space",
            availability: Availability::Always,
            repeat: RepeatPolicy::Never,
        },
        AppCommand::AttachSession(_) => CommandMetadata {
            label: "Attach Session",
            shortcut: "command-only",
            availability: Availability::Always,
            repeat: RepeatPolicy::Never,
        },
        AppCommand::DetachSession(_) => CommandMetadata {
            label: "Detach Session",
            shortcut: "command-only",
            availability: Availability::ActiveTab,
            repeat: RepeatPolicy::Never,
        },
        AppCommand::TerminateSession(_) => CommandMetadata {
            label: "Terminate Session",
            shortcut: "confirmation-only",
            availability: Availability::Always,
            repeat: RepeatPolicy::Never,
        },
        AppCommand::CancelOverlay => CommandMetadata {
            label: "Cancel Overlay",
            shortcut: "Escape",
            availability: Availability::Always,
            repeat: RepeatPolicy::Never,
        },
        AppCommand::ConfirmTerminate(_) => CommandMetadata {
            label: "Confirm Terminate",
            shortcut: "confirmation-only",
            availability: Availability::Always,
            repeat: RepeatPolicy::Never,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(key: &str, modifiers: ModifierSet) -> KeySample {
        KeySample {
            key: key.to_owned(),
            modifiers,
            held: false,
        }
    }

    #[test]
    fn default_shortcuts_are_exact_and_available() {
        let available = CommandAvailability {
            has_active_tab: true,
            has_multiple_tabs: true,
            has_active_pane: true,
            has_multiple_panes: true,
        };
        let modifiers = ModifierSet {
            control: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            CommandRouter::command_for_key(&sample("t", modifiers), available),
            Some(AppCommand::NewTab)
        );
        assert_eq!(
            CommandRouter::command_for_key(&sample("w", modifiers), available),
            Some(AppCommand::ClosePane)
        );
        assert_eq!(
            CommandRouter::command_for_key(&sample("v", modifiers), available),
            Some(AppCommand::Paste)
        );
    }

    #[test]
    fn ordinary_terminal_shortcuts_and_wrong_modifiers_fall_through() {
        let available = CommandAvailability {
            has_active_tab: true,
            has_multiple_tabs: true,
            has_active_pane: true,
            has_multiple_panes: true,
        };
        assert_eq!(
            CommandRouter::command_for_key(
                &sample(
                    "c",
                    ModifierSet {
                        control: true,
                        ..Default::default()
                    }
                ),
                available,
            ),
            None
        );
        assert_eq!(
            CommandRouter::command_for_key(
                &sample(
                    "t",
                    ModifierSet {
                        control: true,
                        alt: true,
                        shift: true,
                        ..Default::default()
                    }
                ),
                available,
            ),
            None
        );
    }

    #[test]
    fn tab_switching_shortcuts_require_multiple_tabs_and_repeat_policy_is_bounded() {
        let available = CommandAvailability {
            has_active_tab: true,
            has_multiple_tabs: false,
            has_active_pane: true,
            has_multiple_panes: false,
        };
        let mut sample = sample(
            "PageDown",
            ModifierSet {
                control: true,
                ..Default::default()
            },
        );
        assert_eq!(CommandRouter::command_for_key(&sample, available), None);
        sample.held = true;
        let available = CommandAvailability {
            has_active_tab: true,
            has_multiple_tabs: true,
            has_active_pane: true,
            has_multiple_panes: true,
        };
        assert_eq!(
            CommandRouter::command_for_key(&sample, available),
            Some(AppCommand::NextTab)
        );
    }

    #[test]
    fn consumed_application_release_is_not_forwarded() {
        assert!(CommandRouter::release_is_consumed("PageDown"));
        assert!(!CommandRouter::release_is_consumed("c"));
    }

    #[test]
    fn metadata_is_the_shortcut_availability_and_repeat_source_of_truth() {
        let metadata = command_metadata(AppCommand::CloseTab);
        assert_eq!(metadata.shortcut, "tab button / targeted action");
        assert_eq!(metadata.availability, Availability::ActiveTab);
        assert_eq!(metadata.repeat, RepeatPolicy::Never);

        let metadata = command_metadata(AppCommand::NextTab);
        assert_eq!(metadata.shortcut, "Ctrl+PageDown");
        assert_eq!(metadata.availability, Availability::MultipleTabs);
        assert_eq!(metadata.repeat, RepeatPolicy::Allowed);
    }

    #[test]
    fn split_and_pane_focus_shortcuts_are_typed_commands() {
        let available = CommandAvailability {
            has_active_tab: true,
            has_multiple_tabs: false,
            has_active_pane: true,
            has_multiple_panes: true,
        };
        let modifiers = ModifierSet {
            control: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(
            CommandRouter::command_for_key(&sample("e", modifiers), available),
            Some(AppCommand::SplitRight)
        );
        assert_eq!(
            CommandRouter::command_for_key(&sample("]", modifiers), available),
            Some(AppCommand::FocusNextPane)
        );
        assert_eq!(
            command_metadata(AppCommand::ClosePane).shortcut,
            "Ctrl+Shift+W"
        );
    }

    #[test]
    fn session_switcher_has_only_the_explicit_default_shortcut() {
        let modifiers = ModifierSet {
            control: true,
            shift: true,
            ..Default::default()
        };
        let available = CommandAvailability::default();
        assert_eq!(
            CommandRouter::command_for_key(&sample(" ", modifiers), available),
            Some(AppCommand::OpenSessionSwitcher)
        );
        assert_eq!(
            command_metadata(AppCommand::TerminateSession(SessionId([1; 16]))).shortcut,
            "confirmation-only"
        );
        assert!(!CommandRouter::release_is_consumed("x"));
    }
}
