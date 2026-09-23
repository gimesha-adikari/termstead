use std::collections::{HashMap, HashSet};

use terminal_core::SessionId;
use uuid::Uuid;

use crate::commands::Direction;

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

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SplitId(Uuid);

impl SplitId {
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
pub enum SplitAxis {
    /// Children are arranged left-to-right.
    Horizontal,
    /// Children are arranged top-to-bottom.
    Vertical,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaneRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl PaneRect {
    #[must_use]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[must_use]
    pub fn center(self) -> (f32, f32) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }
}

#[derive(Clone, Debug)]
pub enum PaneNode {
    Leaf(PaneId),
    Split {
        id: SplitId,
        axis: SplitAxis,
        ratio: f32,
        first: Box<Self>,
        second: Box<Self>,
    },
}

impl PartialEq for PaneNode {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Leaf(left), Self::Leaf(right)) => left == right,
            (
                Self::Split {
                    id: left_id,
                    axis: left_axis,
                    ratio: left_ratio,
                    first: left_first,
                    second: left_second,
                },
                Self::Split {
                    id: right_id,
                    axis: right_axis,
                    ratio: right_ratio,
                    first: right_first,
                    second: right_second,
                },
            ) => {
                left_id == right_id
                    && left_axis == right_axis
                    && left_ratio.to_bits() == right_ratio.to_bits()
                    && left_first == right_first
                    && left_second == right_second
            }
            _ => false,
        }
    }
}

impl Eq for PaneNode {}

impl PaneNode {
    #[must_use]
    pub fn contains_pane(&self, id: PaneId) -> bool {
        match self {
            Self::Leaf(pane_id) => *pane_id == id,
            Self::Split { first, second, .. } => {
                first.contains_pane(id) || second.contains_pane(id)
            }
        }
    }

    #[must_use]
    pub fn pane_by_id(&self, id: PaneId) -> Option<&Self> {
        match self {
            Self::Leaf(pane_id) if *pane_id == id => Some(self),
            Self::Leaf(_) => None,
            Self::Split { first, second, .. } => {
                first.pane_by_id(id).or_else(|| second.pane_by_id(id))
            }
        }
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn split_by_id(&self, id: SplitId) -> Option<&Self> {
        match self {
            Self::Leaf(_) => None,
            Self::Split {
                id: split_id,
                first,
                second,
                ..
            } => {
                if *split_id == id {
                    Some(self)
                } else {
                    first.split_by_id(id).or_else(|| second.split_by_id(id))
                }
            }
        }
    }

    #[must_use]
    pub fn leaf_ids(&self) -> Vec<PaneId> {
        let mut result = Vec::new();
        self.collect_leaf_ids(&mut result);
        result
    }

    fn collect_leaf_ids(&self, result: &mut Vec<PaneId>) {
        match self {
            Self::Leaf(id) => result.push(*id),
            Self::Split { first, second, .. } => {
                first.collect_leaf_ids(result);
                second.collect_leaf_ids(result);
            }
        }
    }

    #[must_use]
    pub fn split_ids(&self) -> Vec<SplitId> {
        let mut result = Vec::new();
        self.collect_split_ids(&mut result);
        result
    }

    fn collect_split_ids(&self, result: &mut Vec<SplitId>) {
        if let Self::Split {
            id, first, second, ..
        } = self
        {
            result.push(*id);
            first.collect_split_ids(result);
            second.collect_split_ids(result);
        }
    }

    #[must_use]
    pub fn first_leaf(&self) -> PaneId {
        match self {
            Self::Leaf(id) => *id,
            Self::Split { first, .. } => first.first_leaf(),
        }
    }

    #[must_use]
    pub fn last_leaf(&self) -> PaneId {
        match self {
            Self::Leaf(id) => *id,
            Self::Split { second, .. } => second.last_leaf(),
        }
    }

    pub fn split_leaf(
        &mut self,
        source: PaneId,
        new_pane: PaneId,
        split_id: SplitId,
        axis: SplitAxis,
        ratio: f32,
    ) -> bool {
        match self {
            Self::Leaf(id) if *id == source => {
                let old = Self::Leaf(*id);
                *self = Self::Split {
                    id: split_id,
                    axis,
                    ratio: clamp_ratio(ratio),
                    first: Box::new(old),
                    second: Box::new(Self::Leaf(new_pane)),
                };
                true
            }
            Self::Leaf(_) => false,
            Self::Split { first, second, .. } => {
                first.split_leaf(source, new_pane, split_id, axis, ratio)
                    || second.split_leaf(source, new_pane, split_id, axis, ratio)
            }
        }
    }

    /// Remove a leaf and collapse its nearest split. Returns the surviving leaf
    /// that replaces the removed branch, or `None` if the target was not found.
    pub fn remove_leaf(&mut self, target: PaneId) -> Option<PaneId> {
        let node = std::mem::replace(self, Self::Leaf(target));
        let (replacement, removed, survivor) = remove_leaf_from(node, target);
        if removed {
            if let Some(replacement) = replacement {
                *self = replacement;
            }
            survivor
        } else {
            *self = replacement.expect("unmatched pane tree remains intact");
            None
        }
    }

    pub fn resize_nearest(&mut self, target: PaneId, direction: Direction, delta: f32) -> bool {
        resize_nearest(self, target, direction, delta)
    }
}

fn remove_leaf_from(node: PaneNode, target: PaneId) -> (Option<PaneNode>, bool, Option<PaneId>) {
    match node {
        PaneNode::Leaf(id) => {
            if id == target {
                (None, true, None)
            } else {
                (Some(PaneNode::Leaf(id)), false, None)
            }
        }
        PaneNode::Split {
            id,
            axis,
            ratio,
            first,
            second,
        } => {
            let (new_first, removed, survivor) = remove_leaf_from(*first, target);
            if removed {
                return match new_first {
                    Some(first) => (
                        Some(PaneNode::Split {
                            id,
                            axis,
                            ratio,
                            first: Box::new(first),
                            second,
                        }),
                        true,
                        survivor,
                    ),
                    None => {
                        let survivor = second.first_leaf();
                        (Some(*second), true, Some(survivor))
                    }
                };
            }

            let (new_second, removed, survivor) = remove_leaf_from(*second, target);
            if removed {
                return match new_second {
                    Some(second) => (
                        Some(PaneNode::Split {
                            id,
                            axis,
                            ratio,
                            first: Box::new(new_first.expect("the first branch remains")),
                            second: Box::new(second),
                        }),
                        true,
                        survivor,
                    ),
                    None => {
                        let first = new_first.expect("the first branch remains");
                        let survivor = first.last_leaf();
                        (Some(first), true, Some(survivor))
                    }
                };
            }

            (
                Some(PaneNode::Split {
                    id,
                    axis,
                    ratio,
                    first: Box::new(new_first.expect("the first branch remains")),
                    second: Box::new(new_second.expect("the second branch remains")),
                }),
                false,
                None,
            )
        }
    }
}

fn resize_nearest(node: &mut PaneNode, target: PaneId, direction: Direction, delta: f32) -> bool {
    let PaneNode::Split {
        axis,
        ratio,
        first,
        second,
        ..
    } = node
    else {
        return false;
    };

    let in_first = first.contains_pane(target);
    let in_second = second.contains_pane(target);
    let relevant = matches!(
        (axis, direction, in_first, in_second),
        (SplitAxis::Horizontal, Direction::Right, true, false)
            | (SplitAxis::Horizontal, Direction::Left, false, true)
            | (SplitAxis::Vertical, Direction::Down, true, false)
            | (SplitAxis::Vertical, Direction::Up, false, true)
    );
    if relevant {
        let signed = match direction {
            Direction::Right | Direction::Down => delta,
            Direction::Left | Direction::Up => -delta,
        };
        *ratio = clamp_ratio(*ratio + signed);
        return true;
    }
    if in_first {
        resize_nearest(first, target, direction, delta)
    } else if in_second {
        resize_nearest(second, target, direction, delta)
    } else {
        false
    }
}

#[must_use]
pub fn clamp_ratio(ratio: f32) -> f32 {
    if ratio.is_finite() {
        ratio.clamp(0.05, 0.95)
    } else {
        0.5
    }
}

#[must_use]
pub fn split_rect(
    bounds: PaneRect,
    axis: SplitAxis,
    ratio: f32,
    min_width: f32,
    min_height: f32,
    separator: f32,
) -> (PaneRect, PaneRect, f32) {
    let separator = separator.max(0.0);
    let available = match axis {
        SplitAxis::Horizontal => (bounds.width - separator).max(0.0),
        SplitAxis::Vertical => (bounds.height - separator).max(0.0),
    };
    let min_first = match axis {
        SplitAxis::Horizontal => min_width.max(0.0),
        SplitAxis::Vertical => min_height.max(0.0),
    };
    let min_second = min_first;
    let mut first_size = available * clamp_ratio(ratio);
    if available >= min_first + min_second {
        first_size = first_size.clamp(min_first, available - min_second);
    }
    let second_size = (available - first_size).max(0.0);
    let actual_ratio = if available > 0.0 {
        first_size / available
    } else {
        0.5
    };
    match axis {
        SplitAxis::Horizontal => (
            PaneRect::new(bounds.x, bounds.y, first_size, bounds.height),
            PaneRect::new(
                bounds.x + first_size + separator,
                bounds.y,
                second_size,
                bounds.height,
            ),
            actual_ratio,
        ),
        SplitAxis::Vertical => (
            PaneRect::new(bounds.x, bounds.y, bounds.width, first_size),
            PaneRect::new(
                bounds.x,
                bounds.y + first_size + separator,
                bounds.width,
                second_size,
            ),
            actual_ratio,
        ),
    }
}

#[must_use]
pub fn layout_panes(
    root: &PaneNode,
    bounds: PaneRect,
    min_width: f32,
    min_height: f32,
    separator: f32,
) -> Vec<(PaneId, PaneRect)> {
    let mut result = Vec::new();
    layout_node(root, bounds, min_width, min_height, separator, &mut result);
    result
}

fn layout_node(
    node: &PaneNode,
    bounds: PaneRect,
    min_width: f32,
    min_height: f32,
    separator: f32,
    result: &mut Vec<(PaneId, PaneRect)>,
) {
    match node {
        PaneNode::Leaf(id) => result.push((*id, bounds)),
        PaneNode::Split {
            axis,
            ratio,
            first,
            second,
            ..
        } => {
            let (first_bounds, second_bounds, _) =
                split_rect(bounds, *axis, *ratio, min_width, min_height, separator);
            layout_node(
                first,
                first_bounds,
                min_width,
                min_height,
                separator,
                result,
            );
            layout_node(
                second,
                second_bounds,
                min_width,
                min_height,
                separator,
                result,
            );
        }
    }
}

#[must_use]
pub fn directional_pane(
    leaves: &[(PaneId, PaneRect)],
    active: PaneId,
    direction: Direction,
) -> Option<PaneId> {
    let (_, source) = leaves.iter().find(|(id, _)| *id == active)?;
    let (source_x, source_y) = source.center();
    let mut candidates = leaves
        .iter()
        .enumerate()
        .filter(|(_, (id, rect))| {
            if *id == active {
                return false;
            }
            let (x, y) = rect.center();
            match direction {
                Direction::Left => x < source_x,
                Direction::Right => x > source_x,
                Direction::Up => y < source_y,
                Direction::Down => y > source_y,
            }
        })
        .map(|(order, (id, rect))| {
            let (x, y) = rect.center();
            let perpendicular_overlap = match direction {
                Direction::Left | Direction::Right => {
                    rect.y < source.y + source.height && rect.y + rect.height > source.y
                }
                Direction::Up | Direction::Down => {
                    rect.x < source.x + source.width && rect.x + rect.width > source.x
                }
            };
            let primary = match direction {
                Direction::Left => source.x - (rect.x + rect.width),
                Direction::Right => rect.x - (source.x + source.width),
                Direction::Up => source.y - (rect.y + rect.height),
                Direction::Down => rect.y - (source.y + source.height),
            };
            let secondary = match direction {
                Direction::Left | Direction::Right => (y - source_y).abs(),
                Direction::Up | Direction::Down => (x - source_x).abs(),
            };
            (
                *id,
                !perpendicular_overlap,
                primary.max(0.0),
                secondary,
                order,
            )
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| {
        left.1
            .cmp(&right.1)
            .then_with(|| left.2.total_cmp(&right.2))
            .then_with(|| left.3.total_cmp(&right.3))
            .then_with(|| left.4.cmp(&right.4))
    });
    candidates.first().map(|candidate| candidate.0)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TabInsertError {
    TabIdAlreadyPresent(TabId),
    PaneIdAlreadyPresent(PaneId),
    SessionAlreadyBound(SessionId),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TabState {
    pub(crate) id: TabId,
    pub(crate) active_pane: PaneId,
    pub(crate) root: PaneNode,
    pane_sessions: HashMap<PaneId, SessionId>,
    pane_titles: HashMap<PaneId, String>,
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
        let title = title.into();
        Self {
            id: TabId::new(),
            active_pane,
            root: PaneNode::Leaf(active_pane),
            pane_sessions: HashMap::from([(active_pane, session_id)]),
            pane_titles: HashMap::from([(active_pane, title.clone())]),
            title,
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
    pub fn pane_ids(&self) -> Vec<PaneId> {
        self.root.leaf_ids()
    }

    #[must_use]
    pub fn split_ids(&self) -> Vec<SplitId> {
        self.root.split_ids()
    }

    #[must_use]
    pub fn root(&self) -> &PaneNode {
        &self.root
    }

    #[must_use]
    pub fn session_id(&self) -> SessionId {
        self.session_for_pane(self.active_pane)
            .expect("active pane has a session")
    }

    #[must_use]
    pub fn session_for_pane(&self, pane_id: PaneId) -> Option<SessionId> {
        self.pane_sessions.get(&pane_id).copied()
    }

    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn title_for_pane(&self, pane_id: PaneId) -> Option<&str> {
        self.pane_titles.get(&pane_id).map(String::as_str)
    }

    pub(crate) fn set_pane_title(&mut self, pane_id: PaneId, title: impl Into<String>) {
        let title = title.into();
        if let Some(existing) = self.pane_titles.get_mut(&pane_id) {
            *existing = title.clone();
        }
        if pane_id == self.active_pane {
            self.title = title;
        }
    }

    pub fn activate_pane(&mut self, pane_id: PaneId) -> bool {
        if !self.root.contains_pane(pane_id) {
            return false;
        }
        self.active_pane = pane_id;
        self.title = self
            .pane_titles
            .get(&pane_id)
            .cloned()
            .unwrap_or_else(|| "Terminal".to_owned());
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub fn split_pane(
        &mut self,
        source: PaneId,
        new_pane: PaneId,
        session_id: SessionId,
        title: impl Into<String>,
        split_id: SplitId,
        axis: SplitAxis,
        ratio: f32,
        activate: bool,
    ) -> bool {
        if !self.root.contains_pane(source)
            || self.root.contains_pane(new_pane)
            || self.split_ids().contains(&split_id)
        {
            return false;
        }
        let title = title.into();
        if !self
            .root
            .split_leaf(source, new_pane, split_id, axis, ratio)
        {
            return false;
        }
        self.pane_sessions.insert(new_pane, session_id);
        self.pane_titles.insert(new_pane, title);
        if activate {
            self.activate_pane(new_pane);
        }
        true
    }

    pub fn remove_pane(&mut self, pane_id: PaneId) -> Option<PaneId> {
        if self.pane_ids().len() <= 1 || !self.pane_sessions.contains_key(&pane_id) {
            return None;
        }
        let survivor = self.root.remove_leaf(pane_id)?;
        self.pane_sessions.remove(&pane_id);
        self.pane_titles.remove(&pane_id);
        if self.active_pane == pane_id {
            self.activate_pane(survivor);
        }
        Some(survivor)
    }

    pub fn resize_pane(&mut self, pane_id: PaneId, direction: Direction, delta: f32) -> bool {
        self.root.resize_nearest(pane_id, direction, delta)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PaneRemoval {
    Pane { tab_id: TabId, survivor: PaneId },
    Tab { tab_id: TabId },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceState {
    pub(crate) id: WorkspaceId,
    pub(crate) tabs: Vec<TabState>,
    pub(crate) active_tab: Option<TabId>,
}

#[allow(dead_code)]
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
        let tab = TabState::with_pane(pane, session_id, title);
        let active_tab = Some(tab.id);
        Self {
            id: WorkspaceId::new(),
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
    pub fn tab_id_for_pane(&self, pane_id: PaneId) -> Option<TabId> {
        self.tabs
            .iter()
            .find(|tab| tab.root.contains_pane(pane_id))
            .map(TabState::id)
    }

    #[must_use]
    pub fn pane_for_session(&self, session_id: SessionId) -> Option<PaneId> {
        self.tabs.iter().find_map(|tab| {
            tab.pane_ids()
                .into_iter()
                .find(|pane_id| tab.session_for_pane(*pane_id) == Some(session_id))
        })
    }

    #[must_use]
    pub fn active_pane_id(&self) -> Option<PaneId> {
        self.active_tab().map(TabState::pane_id)
    }

    #[must_use]
    pub fn active_pane(&self) -> Option<&PaneNode> {
        self.active_pane_id()
            .and_then(|pane_id| self.pane_by_id(pane_id))
    }

    #[must_use]
    pub fn add_tab(&mut self, tab: TabState) -> TabId {
        self.add_tab_checked(tab)
            .expect("runtime tab identities must be unique")
    }

    pub fn add_tab_checked(&mut self, tab: TabState) -> Result<TabId, TabInsertError> {
        if self.tab_by_id(tab.id).is_some() {
            return Err(TabInsertError::TabIdAlreadyPresent(tab.id));
        }
        if tab
            .pane_ids()
            .into_iter()
            .any(|pane_id| self.pane_by_id(pane_id).is_some())
        {
            return Err(TabInsertError::PaneIdAlreadyPresent(tab.pane_id()));
        }
        let session_ids = self.session_ids();
        if tab.pane_ids().into_iter().any(|pane_id| {
            tab.session_for_pane(pane_id)
                .is_some_and(|session| session_ids.contains(&session))
        }) {
            return Err(TabInsertError::SessionAlreadyBound(tab.session_id()));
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

    pub fn activate_pane(&mut self, pane_id: PaneId) -> bool {
        let Some(tab_id) = self.tab_id_for_pane(pane_id) else {
            return false;
        };
        let activated = self
            .tab_by_id_mut(tab_id)
            .is_some_and(|tab| tab.activate_pane(pane_id));
        if activated {
            self.active_tab = Some(tab_id);
        }
        activated
    }

    #[allow(clippy::too_many_arguments)]
    pub fn split_pane(
        &mut self,
        tab_id: TabId,
        source: PaneId,
        new_pane: PaneId,
        session_id: SessionId,
        title: impl Into<String>,
        split_id: SplitId,
        axis: SplitAxis,
        ratio: f32,
        activate: bool,
    ) -> bool {
        if self.pane_by_id(new_pane).is_some()
            || self.session_ids().contains(&session_id)
            || self
                .tabs
                .iter()
                .flat_map(TabState::split_ids)
                .any(|existing| existing == split_id)
        {
            return false;
        }
        self.tab_by_id_mut(tab_id).is_some_and(|tab| {
            tab.split_pane(
                source, new_pane, session_id, title, split_id, axis, ratio, activate,
            )
        })
    }

    pub fn resize_pane(&mut self, pane_id: PaneId, direction: Direction, delta: f32) -> bool {
        self.tab_id_for_pane(pane_id)
            .and_then(|tab_id| self.tab_by_id_mut(tab_id))
            .is_some_and(|tab| tab.resize_pane(pane_id, direction, delta))
    }

    pub fn remove_pane(&mut self, pane_id: PaneId) -> Option<PaneRemoval> {
        let tab_id = self.tab_id_for_pane(pane_id)?;
        let tab_index = self.tabs.iter().position(|tab| tab.id == tab_id)?;
        if self.tabs[tab_index].pane_ids().len() <= 1 {
            self.remove_tab(tab_id)?;
            return Some(PaneRemoval::Tab { tab_id });
        }
        let survivor = self.tabs[tab_index].remove_pane(pane_id)?;
        Some(PaneRemoval::Pane { tab_id, survivor })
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

    fn session_ids(&self) -> HashSet<SessionId> {
        self.tabs
            .iter()
            .flat_map(TabState::pane_ids)
            .filter_map(|pane| self.tabs.iter().find_map(|tab| tab.session_for_pane(pane)))
            .collect()
    }

    pub fn validate_invariants(&self) -> Result<(), String> {
        let mut tab_ids = HashSet::new();
        let mut pane_ids = HashSet::new();
        let mut split_ids = HashSet::new();
        let mut session_ids = HashSet::new();
        for tab in &self.tabs {
            if !tab_ids.insert(tab.id) {
                return Err("duplicate tab id".to_owned());
            }
            let leaves = tab.pane_ids();
            if leaves.is_empty() || !leaves.contains(&tab.active_pane) {
                return Err("active pane is not a leaf".to_owned());
            }
            for pane_id in leaves {
                if !pane_ids.insert(pane_id) {
                    return Err("duplicate pane id".to_owned());
                }
                let session = tab
                    .session_for_pane(pane_id)
                    .ok_or_else(|| "leaf has no session binding".to_owned())?;
                if !session_ids.insert(session) {
                    return Err("duplicate session binding".to_owned());
                }
            }
            for split_id in tab.split_ids() {
                if !split_ids.insert(split_id) {
                    return Err("duplicate split id".to_owned());
                }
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
    use super::*;

    fn session(byte: u8) -> SessionId {
        SessionId([byte; 16])
    }

    #[test]
    fn initial_workspace_contains_one_active_tab_and_leaf() {
        let workspace = WorkspaceState::new_single();
        assert_eq!(workspace.tabs.len(), 1);
        let tab = workspace.active_tab().expect("initial tab is active");
        assert_eq!(workspace.active_tab, Some(tab.id));
        assert_eq!(tab.root, PaneNode::Leaf(tab.active_pane));
        assert_eq!(workspace.pane_by_id(tab.active_pane), Some(&tab.root));
        assert!(workspace.validate_invariants().is_ok());
    }

    #[test]
    fn initial_workspace_generates_distinct_stable_ids() {
        let workspace = WorkspaceState::new_single();
        let tab = &workspace.tabs[0];
        assert_ne!(workspace.id.0, tab.id.0);
        assert_ne!(workspace.id.0, tab.active_pane.0);
        assert_ne!(tab.id.0, tab.active_pane.0);
        assert_eq!(workspace.tab_by_id(tab.id), Some(tab));
    }

    #[test]
    fn tab_lookup_uses_stable_id_not_vector_position() {
        let first = TabState::new(session(1), "first");
        let second = TabState::new(session(2), "second");
        let second_id = second.id;
        let workspace = WorkspaceState {
            id: WorkspaceId::new(),
            tabs: vec![second, first],
            active_tab: Some(second_id),
        };
        assert_eq!(workspace.tab_by_id(second_id).unwrap().id, second_id);
        assert_eq!(workspace.active_tab().unwrap().id, second_id);
    }

    #[test]
    fn active_pane_resolves_to_the_leaf_by_stable_id() {
        let workspace = WorkspaceState::new_single();
        let tab = workspace.active_tab().unwrap();
        assert_eq!(
            workspace.active_pane(),
            Some(&PaneNode::Leaf(tab.active_pane))
        );
    }

    #[test]
    fn pane_lookup_resolves_session_identity_without_using_tab_position() {
        let first_pane = PaneId::new();
        let second_pane = PaneId::new();
        let first = TabState::with_pane(first_pane, session(1), "first");
        let second = TabState::with_pane(second_pane, session(2), "second");
        let first_id = first.id;
        let workspace = WorkspaceState {
            id: WorkspaceId::new(),
            tabs: vec![second, first],
            active_tab: Some(first_id),
        };
        assert_eq!(workspace.pane_for_session(session(1)), Some(first_pane));
        assert_eq!(workspace.pane_for_session(session(2)), Some(second_pane));
    }

    #[test]
    fn split_and_collapse_preserve_leaf_order_and_active_pane() {
        let pane = PaneId::new();
        let mut workspace = WorkspaceState::new_single_with_pane(pane, session(1), "one");
        let tab_id = workspace.active_tab_id().unwrap();
        let second = PaneId::new();
        assert!(workspace.split_pane(
            tab_id,
            pane,
            second,
            session(2),
            "two",
            SplitId::new(),
            SplitAxis::Horizontal,
            0.5,
            true,
        ));
        assert_eq!(
            workspace.tab_by_id(tab_id).unwrap().pane_ids(),
            vec![pane, second]
        );
        assert_eq!(
            workspace.tab_by_id(tab_id).unwrap().title_for_pane(second),
            Some("two")
        );
        assert_eq!(workspace.active_pane_id(), Some(second));
        assert!(matches!(
            workspace.remove_pane(second),
            Some(PaneRemoval::Pane { survivor, .. }) if survivor == pane
        ));
        assert_eq!(workspace.active_pane_id(), Some(pane));
        assert!(workspace.validate_invariants().is_ok());
    }

    #[test]
    fn nested_split_traversal_and_directional_focus_are_deterministic() {
        let a = PaneId::new();
        let b = PaneId::new();
        let c = PaneId::new();
        let right_split = SplitId::new();
        let root = PaneNode::Split {
            id: SplitId::new(),
            axis: SplitAxis::Horizontal,
            ratio: 0.5,
            first: Box::new(PaneNode::Leaf(a)),
            second: Box::new(PaneNode::Split {
                id: right_split,
                axis: SplitAxis::Vertical,
                ratio: 0.5,
                first: Box::new(PaneNode::Leaf(b)),
                second: Box::new(PaneNode::Leaf(c)),
            }),
        };
        let layout = layout_panes(
            &root,
            PaneRect::new(0.0, 0.0, 1000.0, 400.0),
            200.0,
            80.0,
            1.0,
        );
        assert_eq!(root.leaf_ids(), vec![a, b, c]);
        assert!(root.split_by_id(right_split).is_some());
        assert_eq!(directional_pane(&layout, a, Direction::Right), Some(b));
        assert_eq!(directional_pane(&layout, b, Direction::Down), Some(c));
        assert_eq!(directional_pane(&layout, a, Direction::Left), None);
    }

    #[test]
    fn resize_uses_nearest_relevant_ancestor_and_clamps() {
        let a = PaneId::new();
        let b = PaneId::new();
        let mut root = PaneNode::Split {
            id: SplitId::new(),
            axis: SplitAxis::Horizontal,
            ratio: 0.5,
            first: Box::new(PaneNode::Leaf(a)),
            second: Box::new(PaneNode::Leaf(b)),
        };
        assert!(root.resize_nearest(b, Direction::Left, 0.05));
        let PaneNode::Split { ratio, .. } = root else {
            panic!("expected split")
        };
        assert!((ratio - 0.45).abs() < f32::EPSILON);
        assert!(root.resize_nearest(b, Direction::Left, 1.0));
        let PaneNode::Split { ratio, .. } = root else {
            panic!("expected split")
        };
        assert!((ratio - 0.05).abs() < f32::EPSILON);
    }

    #[test]
    fn geometry_respects_minimum_when_space_allows() {
        let bounds = PaneRect::new(0.0, 0.0, 1000.0, 400.0);
        let (first, second, ratio) =
            split_rect(bounds, SplitAxis::Horizontal, 0.01, 200.0, 80.0, 1.0);
        assert!(first.width >= 200.0);
        assert!(second.width >= 200.0);
        assert!((ratio - first.width / 999.0).abs() < 0.001);
    }

    #[test]
    fn empty_workspace_and_tab_removal_repair_active_state() {
        let mut workspace = WorkspaceState::empty();
        assert!(workspace.active_tab().is_none());
        let tab = workspace.add_tab(TabState::new(session(4), "one"));
        let pane = workspace.active_pane_id().unwrap();
        assert!(
            matches!(workspace.remove_pane(pane), Some(PaneRemoval::Tab { tab_id }) if tab_id == tab)
        );
        assert!(workspace.active_tab().is_none());
        assert!(workspace.validate_invariants().is_ok());
    }

    #[test]
    fn duplicate_session_or_pane_is_rejected_by_model() {
        let mut workspace = WorkspaceState::empty();
        let first = workspace.add_tab(TabState::new(session(7), "one"));
        assert!(
            workspace
                .add_tab_checked(TabState::new(session(7), "duplicate"))
                .is_err()
        );
        let duplicate_pane = TabState::with_pane(
            workspace.tab_by_id(first).unwrap().active_pane,
            session(8),
            "duplicate pane",
        );
        assert!(workspace.add_tab_checked(duplicate_pane).is_err());
    }
}
