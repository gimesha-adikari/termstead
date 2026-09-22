use std::collections::HashSet;

use terminal_core::SessionId;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct WorkspaceId(Uuid);

impl WorkspaceId {
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TabId(Uuid);

impl TabId {
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    #[must_use]
    pub fn short(self) -> String {
        self.0.simple().to_string()[..8].to_owned()
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PaneId(Uuid);

impl PaneId {
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    #[must_use]
    pub fn short(self) -> String {
        self.0.simple().to_string()[..8].to_owned()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PaneNode {
    Leaf(PaneId),
}

impl PaneNode {
    fn pane_by_id(&self, id: PaneId) -> Option<&Self> {
        match self {
            Self::Leaf(pane_id) if *pane_id == id => Some(self),
            Self::Leaf(_) => None,
        }
    }

    #[must_use]
    pub fn leaf_id(&self) -> PaneId {
        match self {
            Self::Leaf(id) => *id,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TabState {
    pub(crate) id: TabId,
    pub(crate) active_pane: PaneId,
    pub(crate) root: PaneNode,
    pub(crate) session_id: SessionId,
    pub(crate) title: String,
}

impl TabState {
    #[cfg(test)]
    #[must_use]
    pub fn new(session_id: SessionId, title: impl Into<String>) -> Self {
        Self::with_pane(PaneId::new(), session_id, title)
    }

    #[must_use]
    pub(crate) fn with_pane(
        active_pane: PaneId,
        session_id: SessionId,
        title: impl Into<String>,
    ) -> Self {
        let id = TabId::new();
        Self {
            id,
            active_pane,
            root: PaneNode::Leaf(active_pane),
            session_id,
            title: title.into(),
        }
    }

    #[must_use]
    pub fn id(&self) -> TabId {
        self.id
    }

    #[must_use]
    pub fn pane_id(&self) -> PaneId {
        self.active_pane
    }

    #[must_use]
    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    pub(crate) fn set_title(&mut self, title: impl Into<String>) {
        self.title = title.into();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TabInsertError {
    DuplicateTab(TabId),
    DuplicatePane(PaneId),
    DuplicateSession(SessionId),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceState {
    pub(crate) id: WorkspaceId,
    pub(crate) tabs: Vec<TabState>,
    pub(crate) active_tab: Option<TabId>,
}

impl WorkspaceState {
    #[cfg(test)]
    #[must_use]
    pub fn new_single() -> Self {
        Self::new_single_with_pane(PaneId::new(), SessionId([0; 16]), "Terminal")
    }

    #[must_use]
    pub fn empty() -> Self {
        Self {
            id: WorkspaceId::new(),
            tabs: Vec::new(),
            active_tab: None,
        }
    }

    #[must_use]
    pub(crate) fn new_single_with_pane(
        pane: PaneId,
        session_id: SessionId,
        title: impl Into<String>,
    ) -> Self {
        let id = WorkspaceId::new();
        let tab = TabState::with_pane(pane, session_id, title);
        let active_tab = Some(tab.id);
        Self {
            id,
            tabs: vec![tab],
            active_tab,
        }
    }

    #[must_use]
    pub fn id(&self) -> WorkspaceId {
        self.id
    }

    #[must_use]
    pub fn tab_ids(&self) -> Vec<TabId> {
        self.tabs.iter().map(TabState::id).collect()
    }

    #[must_use]
    pub fn active_tab_id(&self) -> Option<TabId> {
        self.active_tab
    }

    #[must_use]
    pub fn active_tab(&self) -> Option<&TabState> {
        self.active_tab.and_then(|id| self.tab_by_id(id))
    }

    pub(crate) fn active_tab_mut(&mut self) -> Option<&mut TabState> {
        let id = self.active_tab?;
        self.tab_by_id_mut(id)
    }

    #[must_use]
    pub fn tab_by_id(&self, id: TabId) -> Option<&TabState> {
        self.tabs.iter().find(|tab| tab.id == id)
    }

    pub(crate) fn tab_by_id_mut(&mut self, id: TabId) -> Option<&mut TabState> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    #[must_use]
    pub fn pane_by_id(&self, id: PaneId) -> Option<&PaneNode> {
        self.tabs.iter().find_map(|tab| tab.root.pane_by_id(id))
    }

    #[must_use]
    pub fn active_pane(&self) -> Option<&PaneNode> {
        let pane_id = self.active_tab()?.active_pane;
        self.pane_by_id(pane_id)
    }

    #[must_use]
    pub fn add_tab(&mut self, tab: TabState) -> TabId {
        self.add_tab_checked(tab)
            .expect("runtime tab identities must be unique")
    }

    pub fn add_tab_checked(&mut self, tab: TabState) -> Result<TabId, TabInsertError> {
        if self.tab_by_id(tab.id).is_some() {
            return Err(TabInsertError::DuplicateTab(tab.id));
        }
        if self.pane_by_id(tab.active_pane).is_some() {
            return Err(TabInsertError::DuplicatePane(tab.active_pane));
        }
        if self
            .tabs
            .iter()
            .any(|item| item.session_id == tab.session_id)
        {
            return Err(TabInsertError::DuplicateSession(tab.session_id));
        }

        let index = self
            .active_tab
            .and_then(|active| self.tabs.iter().position(|item| item.id == active))
            .map_or(self.tabs.len(), |index| index + 1);
        let id = tab.id;
        self.tabs.insert(index, tab);
        self.active_tab.get_or_insert(id);
        Ok(id)
    }

    pub fn activate(&mut self, id: TabId) -> bool {
        if self.tab_by_id(id).is_some() {
            self.active_tab = Some(id);
            true
        } else {
            false
        }
    }

    #[must_use]
    pub fn next_tab(&self) -> Option<TabId> {
        self.relative_tab(1)
    }

    #[must_use]
    pub fn previous_tab(&self) -> Option<TabId> {
        self.relative_tab(-1)
    }

    fn relative_tab(&self, direction: isize) -> Option<TabId> {
        let active = self.active_tab?;
        if self.tabs.len() < 2 {
            return Some(active);
        }
        let index = self.tabs.iter().position(|tab| tab.id == active)? as isize;
        let next = (index + direction).rem_euclid(self.tabs.len() as isize) as usize;
        Some(self.tabs[next].id)
    }

    pub fn remove_tab(&mut self, id: TabId) -> Option<TabState> {
        let index = self.tabs.iter().position(|tab| tab.id == id)?;
        let removed_active = self.active_tab == Some(id);
        let removed = self.tabs.remove(index);
        if removed_active {
            self.active_tab = if self.tabs.is_empty() {
                None
            } else if index < self.tabs.len() {
                Some(self.tabs[index].id)
            } else {
                Some(self.tabs[index - 1].id)
            };
        } else {
            self.repair_active();
        }
        Some(removed)
    }

    pub fn repair_active(&mut self) {
        if self
            .active_tab
            .is_some_and(|id| self.tab_by_id(id).is_some())
        {
            return;
        }
        self.active_tab = self.tabs.first().map(TabState::id);
    }

    #[must_use]
    pub fn validate_invariants(&self) -> Result<(), String> {
        let mut tab_ids = HashSet::new();
        let mut pane_ids = HashSet::new();
        let mut session_ids = HashSet::new();
        for tab in &self.tabs {
            if !tab_ids.insert(tab.id) {
                return Err("duplicate tab id".to_owned());
            }
            if !pane_ids.insert(tab.active_pane) || tab.root.leaf_id() != tab.active_pane {
                return Err("tab pane is not a unique leaf".to_owned());
            }
            if !session_ids.insert(tab.session_id) {
                return Err("duplicate session binding".to_owned());
            }
        }
        if let Some(active) = self.active_tab
            && !tab_ids.contains(&active)
        {
            return Err("active tab is missing".to_owned());
        }
        if self.tabs.is_empty() && self.active_tab.is_some() {
            return Err("empty workspace has an active tab".to_owned());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn initial_workspace_contains_one_active_tab_and_leaf() {
        let workspace = super::WorkspaceState::new_single();

        assert_eq!(workspace.tabs.len(), 1);
        let tab = workspace.active_tab().expect("initial tab is active");
        assert_eq!(workspace.active_tab, Some(tab.id));
        assert_eq!(tab.root, super::PaneNode::Leaf(tab.active_pane));
        assert_eq!(workspace.pane_by_id(tab.active_pane), Some(&tab.root));
        assert!(workspace.validate_invariants().is_ok());
    }

    #[test]
    fn initial_workspace_generates_distinct_stable_ids() {
        let workspace = super::WorkspaceState::new_single();
        let tab = &workspace.tabs[0];

        assert_ne!(workspace.id.0, tab.id.0);
        assert_ne!(workspace.id.0, tab.active_pane.0);
        assert_ne!(tab.id.0, tab.active_pane.0);
        assert_eq!(workspace.tab_by_id(tab.id), Some(tab));
        assert_eq!(workspace.tab_by_id(tab.id), Some(tab));
    }

    #[test]
    fn tab_lookup_uses_stable_id_not_vector_position() {
        let first = super::TabState::new(terminal_core::SessionId([1; 16]), "first");
        let second = super::TabState::new(terminal_core::SessionId([2; 16]), "second");
        let second_id = second.id;
        let workspace = super::WorkspaceState {
            id: super::WorkspaceId::new(),
            tabs: vec![second, first],
            active_tab: Some(second_id),
        };

        assert_eq!(workspace.tab_by_id(second_id).unwrap().id, second_id);
        assert_eq!(workspace.active_tab().unwrap().id, second_id);
    }

    #[test]
    fn active_pane_resolves_to_the_leaf_by_stable_id() {
        let workspace = super::WorkspaceState::new_single();
        let tab = workspace.active_tab().unwrap();

        assert_eq!(
            workspace.active_pane(),
            Some(&super::PaneNode::Leaf(tab.active_pane))
        );
    }

    #[test]
    fn empty_workspace_has_no_active_tab_or_pane() {
        let workspace = super::WorkspaceState::empty();

        assert!(workspace.tabs.is_empty());
        assert!(workspace.active_tab().is_none());
        assert!(workspace.active_pane().is_none());
    }

    #[test]
    fn adding_tabs_inserts_after_active_and_keeps_unique_session_bindings() {
        let mut workspace = super::WorkspaceState::empty();
        let first = workspace.add_tab(super::TabState::new(
            terminal_core::SessionId([1; 16]),
            "one",
        ));
        let second = workspace.add_tab(super::TabState::new(
            terminal_core::SessionId([2; 16]),
            "two",
        ));
        let third = workspace.add_tab(super::TabState::new(
            terminal_core::SessionId([3; 16]),
            "three",
        ));

        assert_eq!(workspace.tab_ids(), vec![first, third, second]);
        assert!(workspace.activate(second));
        assert_eq!(workspace.active_tab_id(), Some(second));
        assert_eq!(workspace.next_tab(), Some(first));
        assert_eq!(workspace.previous_tab(), Some(third));
        assert!(workspace.validate_invariants().is_ok());
    }

    #[test]
    fn removal_repairs_active_tab_for_middle_last_and_final_cases() {
        let mut workspace = super::WorkspaceState::empty();
        let first = workspace.add_tab(super::TabState::new(
            terminal_core::SessionId([4; 16]),
            "one",
        ));
        let second = workspace.add_tab(super::TabState::new(
            terminal_core::SessionId([5; 16]),
            "two",
        ));
        let third = workspace.add_tab(super::TabState::new(
            terminal_core::SessionId([6; 16]),
            "three",
        ));

        workspace.activate(second);
        assert_eq!(workspace.remove_tab(second).unwrap().id(), second);
        assert_eq!(workspace.active_tab_id(), Some(third));
        assert_eq!(workspace.remove_tab(third).unwrap().id(), third);
        assert_eq!(workspace.active_tab_id(), Some(first));
        assert_eq!(workspace.remove_tab(first).unwrap().id(), first);
        assert_eq!(workspace.active_tab_id(), None);
        assert!(workspace.validate_invariants().is_ok());
    }

    #[test]
    fn duplicate_session_or_pane_is_rejected_by_model() {
        let mut workspace = super::WorkspaceState::empty();
        let session = terminal_core::SessionId([7; 16]);
        let first = workspace.add_tab(super::TabState::new(session, "one"));
        assert!(
            workspace
                .add_tab_checked(super::TabState::new(session, "duplicate"))
                .is_err()
        );

        let duplicate_pane = super::TabState::with_pane(
            workspace.tab_by_id(first).unwrap().active_pane,
            terminal_core::SessionId([8; 16]),
            "duplicate pane",
        );
        assert!(workspace.add_tab_checked(duplicate_pane).is_err());
    }
}
