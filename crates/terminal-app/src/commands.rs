#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum AppCommand {
    NewTab,
    CloseTab,
    NextTab,
    PreviousTab,
    Paste,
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
}

pub struct CommandRouter;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyRoute {
    App(AppCommand),
    Consumed,
    Terminal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RepeatPolicy {
    Never,
    Allowed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommandMetadata {
    pub label: &'static str,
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
            "t" | "w" | "pagedown" | "pageup" | "v"
        )
    }

    fn matching_command(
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
        if exact(true, true, false, false, false) && key == "t" {
            return Some(AppCommand::NewTab);
        }
        if exact(true, true, false, false, false) && key == "w" {
            return availability.has_active_tab.then_some(AppCommand::CloseTab);
        }
        if exact(true, false, false, false, false) && key == "pagedown" {
            return availability
                .has_multiple_tabs
                .then_some(AppCommand::NextTab);
        }
        if exact(true, false, false, false, false) && key == "pageup" {
            return availability
                .has_multiple_tabs
                .then_some(AppCommand::PreviousTab);
        }
        if exact(true, true, false, false, false) && key == "v" {
            return availability.has_active_tab.then_some(AppCommand::Paste);
        }
        None
    }
}

#[must_use]
pub fn command_metadata(command: AppCommand) -> CommandMetadata {
    match command {
        AppCommand::NewTab => CommandMetadata {
            label: "New Terminal",
            repeat: RepeatPolicy::Never,
        },
        AppCommand::CloseTab => CommandMetadata {
            label: "Close Tab",
            repeat: RepeatPolicy::Never,
        },
        AppCommand::NextTab => CommandMetadata {
            label: "Next Tab",
            repeat: RepeatPolicy::Allowed,
        },
        AppCommand::PreviousTab => CommandMetadata {
            label: "Previous Tab",
            repeat: RepeatPolicy::Allowed,
        },
        AppCommand::Paste => CommandMetadata {
            label: "Paste",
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
            Some(AppCommand::CloseTab)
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
}
