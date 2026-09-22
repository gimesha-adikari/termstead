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
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PaneId(Uuid);

impl PaneId {
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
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
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TabState {
    pub(crate) id: TabId,
    pub(crate) active_pane: PaneId,
    pub(crate) root: PaneNode,
}

impl TabState {
    #[cfg(test)]
    #[must_use]
    pub fn new() -> Self {
        Self::with_pane(PaneId::new())
    }

    fn with_pane(active_pane: PaneId) -> Self {
        let id = TabId::new();
        Self {
            id,
            active_pane,
            root: PaneNode::Leaf(active_pane),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceState {
    pub(crate) id: WorkspaceId,
    pub(crate) tabs: Vec<TabState>,
    pub(crate) active_tab: TabId,
}

impl WorkspaceState {
    #[cfg(test)]
    #[must_use]
    pub fn new_single() -> Self {
        Self::new_single_with_pane(PaneId::new())
    }

    #[must_use]
    pub(crate) fn new_single_with_pane(pane: PaneId) -> Self {
        let id = WorkspaceId::new();
        let tab = TabState::with_pane(pane);
        let active_tab = tab.id;
        Self {
            id,
            tabs: vec![tab],
            active_tab,
        }
    }

    #[must_use]
    pub fn active_tab(&self) -> Option<&TabState> {
        self.tab_by_id(self.active_tab)
    }

    #[must_use]
    pub fn tab_by_id(&self, id: TabId) -> Option<&TabState> {
        self.tabs.iter().find(|tab| tab.id == id)
    }

    #[must_use]
    pub fn active_pane(&self) -> Option<&PaneNode> {
        let pane_id = self.active_tab()?.active_pane;
        self.pane_by_id(pane_id)
    }

    #[must_use]
    pub fn pane_by_id(&self, id: PaneId) -> Option<&PaneNode> {
        self.tabs.iter().find_map(|tab| tab.root.pane_by_id(id))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn initial_workspace_contains_one_active_tab_and_leaf() {
        let workspace = super::WorkspaceState::new_single();

        assert_eq!(workspace.tabs.len(), 1);
        let tab = workspace.active_tab().expect("initial tab is active");
        assert_eq!(workspace.active_tab, tab.id);
        assert_eq!(tab.root, super::PaneNode::Leaf(tab.active_pane));
        assert_eq!(workspace.pane_by_id(tab.active_pane), Some(&tab.root));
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
        let first = super::TabState::new();
        let second = super::TabState::new();
        let second_id = second.id;
        let workspace = super::WorkspaceState {
            id: super::WorkspaceId::new(),
            tabs: vec![second, first],
            active_tab: second_id,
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
}
