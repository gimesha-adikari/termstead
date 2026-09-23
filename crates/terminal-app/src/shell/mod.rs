pub mod model;

use std::collections::HashMap;
use std::time::Instant;

use gpui::{
    AnyElement, AppContext, Context, Entity, FocusHandle, IntoElement, KeyDownEvent, KeyUpEvent,
    Render, SharedString, Window, div, prelude::*, px, relative, rgb,
};
use terminal_core::{
    FullSnapshot, SessionControlState, SessionId, SessionLifecycle, SessionSummary,
};

use super::{
    AppArgs, BenchmarkConfig, TabAcceptanceAction, TabAcceptanceMetrics, TermsteadView,
    WorkerCommand, WorkerHandle, WorkerUpdate,
};
use crate::commands::{
    AppCommand, CommandAvailability, CommandRouter, Direction, KeySample, ModifierSet, ResizeStep,
};
use model::{
    PaneId, PaneNode, PaneRect, PaneRemoval, SplitAxis, SplitId, TabId, TabState, WorkspaceState,
    directional_pane, layout_panes,
};

const PANE_SEPARATOR: f32 = 1.0;
const PANE_LAYOUT_MARGIN: f32 = 8.0;

fn pane_minimums(cell_width: f32, cell_height: f32) -> (f32, f32) {
    // GPUI flex borders and fractional layout rounding consume a small amount
    // of the wrapper's size. Keep the terminal canvas at the requested
    // 20-by-4 minimum after those decorations are applied.
    (
        cell_width * 20.0 + PANE_LAYOUT_MARGIN,
        cell_height * 4.0 + PANE_LAYOUT_MARGIN,
    )
}

struct PaneRuntime {
    session_id: SessionId,
    terminal: Entity<TermsteadView>,
}

struct TabRuntime {
    panes: HashMap<PaneId, PaneRuntime>,
}

struct PendingSplit {
    tab_id: TabId,
    source_pane: PaneId,
    split_id: SplitId,
    axis: SplitAxis,
    activate: bool,
}

#[derive(Clone, Debug)]
enum OverlayState {
    Closed,
    Switcher {
        query: String,
        selected: usize,
        generation: u64,
        loading: bool,
        error: Option<String>,
    },
    ConfirmTerminate {
        session_id: SessionId,
        generation: u64,
        title: String,
        waiting: bool,
        error: Option<String>,
    },
}

pub struct WindowShell {
    worker: WorkerHandle,
    workspace: WorkspaceState,
    runtimes: HashMap<TabId, TabRuntime>,
    pending_tabs: HashMap<PaneId, bool>,
    pending_splits: HashMap<PaneId, PendingSplit>,
    pane_bounds: HashMap<PaneId, PaneRect>,
    args: AppArgs,
    benchmark: BenchmarkConfig,
    started: Instant,
    consumed_key: Option<String>,
    status: Option<String>,
    overlay_focus: FocusHandle,
    overlay: OverlayState,
    session_rows: Vec<SessionSummary>,
    overlay_return_pane: Option<PaneId>,
    pending_attaches: HashMap<PaneId, SessionId>,
    next_overlay_generation: u64,
}

impl WindowShell {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        snapshot: FullSnapshot,
        worker: WorkerHandle,
        pane_id: PaneId,
        args: &AppArgs,
        benchmark: BenchmarkConfig,
        started: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let session_id = snapshot.session_id;
        let title = tab_title(&snapshot.title, session_id);
        let terminal = cx.new(|cx| {
            TermsteadView::new(
                snapshot,
                worker.clone(),
                pane_id,
                true,
                true,
                args,
                benchmark.clone(),
                started,
                window,
                cx,
            )
            .expect("validated initial terminal snapshot")
        });
        let workspace = WorkspaceState::new_single_with_pane(pane_id, session_id, title);
        let tab_id = workspace
            .active_tab_id()
            .expect("initial workspace has an active tab");
        Self {
            worker,
            workspace,
            runtimes: HashMap::from([(
                tab_id,
                TabRuntime {
                    panes: HashMap::from([(
                        pane_id,
                        PaneRuntime {
                            session_id,
                            terminal,
                        },
                    )]),
                },
            )]),
            pending_tabs: HashMap::new(),
            pending_splits: HashMap::new(),
            pane_bounds: HashMap::new(),
            args: args.clone(),
            benchmark,
            started,
            consumed_key: None,
            status: None,
            overlay_focus: cx.focus_handle(),
            overlay: OverlayState::Closed,
            session_rows: Vec::new(),
            overlay_return_pane: None,
            pending_attaches: HashMap::new(),
            next_overlay_generation: 0,
        }
    }

    pub(crate) fn pump_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let updates = self.worker.drain();
        let mut shell_changed = false;
        for update in updates {
            match update {
                WorkerUpdate::BindingReady { pane_id, snapshot } => {
                    if self.pending_tabs.contains_key(&pane_id) {
                        self.install_tab(pane_id, snapshot, window, cx);
                    } else if self.pending_splits.contains_key(&pane_id) {
                        self.install_split(pane_id, snapshot, window, cx);
                    } else {
                        // A request was cancelled before its authoritative attach
                        // response arrived. Do not leave an unowned attachment alive.
                        self.worker.send(pane_id, WorkerCommand::CloseBinding);
                    }
                    shell_changed = true;
                }
                WorkerUpdate::Title { pane_id, title } => {
                    if let Some(tab_id) = self.workspace.tab_id_for_pane(pane_id)
                        && let Some(tab) = self.workspace.tab_by_id_mut(tab_id)
                    {
                        let session_id = tab
                            .session_for_pane(pane_id)
                            .expect("title belongs to a bound pane");
                        tab.set_pane_title(pane_id, tab_title(&title, session_id));
                        shell_changed = true;
                    }
                }
                WorkerUpdate::BindingFailed { pane_id, error } => {
                    self.pending_tabs.remove(&pane_id);
                    self.pending_splits.remove(&pane_id);
                    self.status = Some(error.clone());
                    eprintln!("termstead: terminal binding failed: {error}");
                    shell_changed = true;
                }
                WorkerUpdate::SessionList {
                    generation,
                    sessions,
                } => {
                    if switcher_accepts_discovery_generation(&self.overlay, generation)
                        && let OverlayState::Switcher { loading, error, .. } = &mut self.overlay
                    {
                        // A list response is scoped to the switcher generation
                        // that initiated it. In particular, an older response
                        // must not overwrite a reopened switcher's newer view.
                        self.session_rows = sessions;
                        *loading = false;
                        *error = None;
                        shell_changed = true;
                    }
                }
                WorkerUpdate::SessionTerminated {
                    generation,
                    session_id,
                    lifecycle,
                    revision,
                } => {
                    if let OverlayState::ConfirmTerminate {
                        generation: current,
                        waiting,
                        ..
                    } = &mut self.overlay
                        && *current == generation
                    {
                        *waiting = false;
                    }
                    if lifecycle != SessionLifecycle::Exited {
                        self.status = Some(format!(
                            "termination requested at revision {}; waiting for terminald to report exit",
                            revision.0
                        ));
                    } else {
                        self.status = Some("session terminated".to_owned());
                    }
                    if let Some(pane_id) = self.workspace.pane_for_session(session_id) {
                        self.close_pane(pane_id, window, cx);
                    }
                    self.close_overlay(window, cx);
                    self.next_overlay_generation = self.next_overlay_generation.wrapping_add(1);
                    let generation = self.next_overlay_generation;
                    let _ = self
                        .worker
                        .send_global(WorkerCommand::ListSessions { generation });
                    shell_changed = true;
                }
                WorkerUpdate::SessionActionFailed {
                    generation,
                    session_id,
                    error,
                } => {
                    match &mut self.overlay {
                        OverlayState::Switcher {
                            generation: current,
                            error: target,
                            ..
                        }
                        | OverlayState::ConfirmTerminate {
                            generation: current,
                            error: target,
                            ..
                        } if *current == generation => {
                            *target = Some(error.clone());
                        }
                        _ => {}
                    }
                    self.status = Some(error);
                    let _ = session_id;
                    shell_changed = true;
                }
                update @ (WorkerUpdate::Snapshot { .. }
                | WorkerUpdate::Deltas { .. }
                | WorkerUpdate::Error { .. }
                | WorkerUpdate::Disconnected { .. }) => {
                    if let Some(pane_id) = update_pane_id(&update) {
                        let active_tab = self.workspace.active_tab_id();
                        let pane_tab = self.workspace.tab_id_for_pane(pane_id);
                        if active_tab == pane_tab
                            && let Some(runtime) = self.runtime_for_pane(pane_id)
                        {
                            runtime
                                .terminal
                                .update(cx, |view, cx| view.apply_updates([update], cx));
                        }
                    } else if let WorkerUpdate::Disconnected { error, .. } = update {
                        self.status = Some(format!("terminald disconnected: {error}"));
                        shell_changed = true;
                    }
                }
            }
        }
        if shell_changed {
            cx.notify();
        }
    }

    fn install_tab(
        &mut self,
        pane_id: PaneId,
        snapshot: FullSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(activate) = self.pending_tabs.remove(&pane_id) else {
            return;
        };
        self.pending_attaches.remove(&pane_id);
        let activate = activate || self.workspace.active_tab_id().is_none();
        if activate {
            self.blur_and_hide_active_tab(window, cx);
        }

        let session_id = snapshot.session_id;
        let title = tab_title(&snapshot.title, session_id);
        let terminal = cx.new(|cx| {
            TermsteadView::new(
                snapshot,
                self.worker.clone(),
                pane_id,
                activate,
                activate,
                &self.args,
                self.benchmark.clone(),
                self.started,
                window,
                cx,
            )
            .expect("validated newly-created terminal snapshot")
        });
        let tab_id = self
            .workspace
            .add_tab(TabState::with_pane(pane_id, session_id, title));
        self.runtimes.insert(
            tab_id,
            TabRuntime {
                panes: HashMap::from([(
                    pane_id,
                    PaneRuntime {
                        session_id,
                        terminal,
                    },
                )]),
            },
        );
        if activate {
            self.workspace.activate(tab_id);
        }
        self.worker
            .send(pane_id, WorkerCommand::SetVisible(activate));
        self.status = None;
    }

    fn install_split(
        &mut self,
        pane_id: PaneId,
        snapshot: FullSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.pending_splits.remove(&pane_id) else {
            self.worker.send(pane_id, WorkerCommand::CloseBinding);
            return;
        };
        if self.workspace.tab_by_id(pending.tab_id).is_none()
            || self.workspace.pane_by_id(pending.source_pane).is_none()
        {
            self.worker.send(pane_id, WorkerCommand::CloseBinding);
            return;
        }
        let tab_is_active = self.workspace.active_tab_id() == Some(pending.tab_id);
        let activate = pending.activate
            && tab_is_active
            && self.workspace.active_pane_id() == Some(pending.source_pane);
        if activate {
            if let Some(runtime) = self.runtime_for_pane(pending.source_pane) {
                runtime.terminal.update(cx, |view, _| view.blur_terminal());
            }
        }
        let session_id = snapshot.session_id;
        let title = tab_title(&snapshot.title, session_id);
        let terminal = cx.new(|cx| {
            TermsteadView::new(
                snapshot,
                self.worker.clone(),
                pane_id,
                tab_is_active,
                false,
                &self.args,
                self.benchmark.clone(),
                self.started,
                window,
                cx,
            )
            .expect("validated newly-created split snapshot")
        });
        if !self.workspace.split_pane(
            pending.tab_id,
            pending.source_pane,
            pane_id,
            session_id,
            title,
            pending.split_id,
            pending.axis,
            0.5,
            activate,
        ) {
            self.worker.send(pane_id, WorkerCommand::CloseBinding);
            return;
        }
        self.runtimes
            .get_mut(&pending.tab_id)
            .expect("split target tab has a runtime")
            .panes
            .insert(
                pane_id,
                PaneRuntime {
                    session_id,
                    terminal,
                },
            );
        self.worker
            .send(pane_id, WorkerCommand::SetVisible(tab_is_active));
        if activate {
            self.focus_pane(pane_id, window, cx);
        }
        self.status = None;
    }

    fn request_new_tab(&mut self) {
        let pane_id = PaneId::new();
        for activate in self.pending_tabs.values_mut() {
            *activate = false;
        }
        self.pending_tabs.insert(pane_id, true);
        if !self.worker.send(pane_id, WorkerCommand::CreateSession) {
            self.pending_tabs.remove(&pane_id);
            self.status = Some("unable to request a new terminal".to_owned());
        }
    }

    fn request_attach_session(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(pane_id) = self.workspace.pane_for_session(session_id) {
            self.focus_pane(pane_id, window, cx);
            return;
        }
        let pane_id = PaneId::new();
        for activate in self.pending_tabs.values_mut() {
            *activate = false;
        }
        self.pending_tabs.insert(pane_id, true);
        self.pending_attaches.insert(pane_id, session_id);
        if !self
            .worker
            .send(pane_id, WorkerCommand::AttachSession(session_id))
        {
            self.pending_tabs.remove(&pane_id);
            self.pending_attaches.remove(&pane_id);
            self.status = Some("unable to attach the selected session".to_owned());
        }
    }

    fn activate_session_by_id(
        &mut self,
        session_id: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = if let OverlayState::Switcher { query, .. } = &self.overlay {
            self.filtered_sessions(query)
                .iter()
                .position(|session| session.session_id == session_id)
        } else {
            None
        };
        if let Some(index) = selected
            && let OverlayState::Switcher { selected, .. } = &mut self.overlay
        {
            *selected = index;
        }
        self.activate_selected_session(window, cx);
    }

    fn request_split(&mut self, axis: SplitAxis) {
        let Some(tab) = self.workspace.active_tab() else {
            return;
        };
        let source_pane = tab.pane_id();
        if self
            .pending_splits
            .values()
            .any(|pending| pending.source_pane == source_pane)
        {
            return;
        }
        let Some(tab_id) = self.workspace.active_tab_id() else {
            return;
        };
        let pane_id = PaneId::new();
        self.pending_splits.insert(
            pane_id,
            PendingSplit {
                tab_id,
                source_pane,
                split_id: SplitId::new(),
                axis,
                activate: true,
            },
        );
        if !self.worker.send(pane_id, WorkerCommand::CreateSession) {
            self.pending_splits.remove(&pane_id);
            self.status = Some("unable to request split terminal".to_owned());
        }
    }

    fn activate_tab(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.active_tab_id() == Some(tab_id) {
            return;
        }
        if self.workspace.tab_by_id(tab_id).is_none() {
            return;
        }
        for activate in self.pending_tabs.values_mut() {
            *activate = false;
        }
        self.blur_and_hide_active_tab(window, cx);
        if !self.workspace.activate(tab_id) {
            return;
        }
        self.show_tab_and_focus_active(tab_id, window, cx);
        cx.notify();
    }

    fn blur_and_hide_active_tab(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab_id) = self.workspace.active_tab_id() else {
            return;
        };
        if let Some(runtime) = self.runtimes.get_mut(&tab_id) {
            for pane in runtime.panes.values_mut() {
                pane.terminal.update(cx, |view, _| view.blur_terminal());
                pane.terminal.update(cx, |view, _| view.hide());
            }
        }
    }

    fn show_tab_and_focus_active(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_pane = self.workspace.tab_by_id(tab_id).map(TabState::pane_id);
        if let Some(runtime) = self.runtimes.get_mut(&tab_id) {
            for (pane_id, pane) in &mut runtime.panes {
                pane.terminal.update(cx, |view, _| view.show());
                if Some(*pane_id) == active_pane {
                    pane.terminal
                        .update(cx, |view, _| view.focus_terminal(window));
                }
            }
        }
    }

    fn focus_pane(&mut self, pane_id: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab_id) = self.workspace.tab_id_for_pane(pane_id) else {
            return;
        };
        if self.workspace.active_tab_id() != Some(tab_id) {
            self.activate_tab(tab_id, window, cx);
        }
        let old_pane = self.workspace.active_pane_id();
        if old_pane == Some(pane_id) {
            if let Some(runtime) = self.runtime_for_pane(pane_id) {
                runtime
                    .terminal
                    .update(cx, |view, _| view.focus_terminal(window));
            }
            return;
        }
        if let Some(old_pane) = old_pane
            && let Some(runtime) = self.runtime_for_pane(old_pane)
        {
            runtime.terminal.update(cx, |view, _| view.blur_terminal());
        }
        if !self.workspace.activate_pane(pane_id) {
            return;
        }
        if let Some(runtime) = self.runtime_for_pane(pane_id) {
            runtime
                .terminal
                .update(cx, |view, _| view.focus_terminal(window));
        }
        cx.notify();
    }

    fn close_tab(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(_tab) = self.workspace.tab_by_id(tab_id).cloned() else {
            return;
        };
        let was_active = self.workspace.active_tab_id() == Some(tab_id);
        for pending_pane in self
            .pending_splits
            .iter()
            .filter_map(|(pane_id, pending)| (pending.tab_id == tab_id).then_some(*pane_id))
            .collect::<Vec<_>>()
        {
            self.pending_splits.remove(&pending_pane);
            self.worker.send(pending_pane, WorkerCommand::CloseBinding);
        }
        if let Some(runtime) = self.runtimes.remove(&tab_id) {
            for (pane_id, pane) in runtime.panes {
                pane.terminal.update(cx, |view, _| {
                    view.blur_terminal();
                    view.hide();
                });
                self.worker.send(pane_id, WorkerCommand::CloseBinding);
            }
        }
        self.workspace.remove_tab(tab_id);
        if was_active {
            if let Some(new_active) = self.workspace.active_tab_id() {
                self.show_tab_and_focus_active(new_active, window, cx);
            }
        }
        cx.notify();
    }

    fn close_pane(&mut self, pane_id: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab_id) = self.workspace.tab_id_for_pane(pane_id) else {
            return;
        };
        let pane_count = self
            .workspace
            .tab_by_id(tab_id)
            .map_or(0, |tab| tab.pane_ids().len());
        if pane_count <= 1 {
            self.close_tab(tab_id, window, cx);
            return;
        }
        let was_active = self.workspace.active_pane_id() == Some(pane_id);
        if let Some(runtime) = self.runtime_for_pane(pane_id) {
            runtime.terminal.update(cx, |view, _| {
                view.blur_terminal();
                view.hide();
            });
        }
        for pending_pane in self
            .pending_splits
            .iter()
            .filter_map(|(pending_pane, pending)| {
                (pending.tab_id == tab_id && pending.source_pane == pane_id)
                    .then_some(*pending_pane)
            })
            .collect::<Vec<_>>()
        {
            self.pending_splits.remove(&pending_pane);
            self.worker.send(pending_pane, WorkerCommand::CloseBinding);
        }
        self.worker.send(pane_id, WorkerCommand::CloseBinding);
        let removal = self.workspace.remove_pane(pane_id);
        if let Some(PaneRemoval::Pane { survivor, .. }) = removal {
            if let Some(runtime) = self.runtimes.get_mut(&tab_id) {
                runtime.panes.remove(&pane_id);
            }
            if was_active && self.workspace.active_tab_id() == Some(tab_id) {
                self.focus_pane(survivor, window, cx);
            }
        } else if removal.is_some() {
            if let Some(runtime) = self.runtimes.get_mut(&tab_id) {
                runtime.panes.remove(&pane_id);
            }
        }
        cx.notify();
    }

    fn open_session_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.overlay, OverlayState::Closed) {
            return;
        }
        self.overlay_return_pane = self.active_pane_id();
        if let Some(pane_id) = self.overlay_return_pane
            && let Some(runtime) = self.runtime_for_pane(pane_id)
        {
            runtime.terminal.update(cx, |view, _| view.blur_terminal());
        }
        self.next_overlay_generation = self.next_overlay_generation.wrapping_add(1);
        let generation = self.next_overlay_generation;
        self.overlay = OverlayState::Switcher {
            query: String::new(),
            selected: 0,
            generation,
            loading: true,
            error: None,
        };
        let _ = self
            .worker
            .send_global(WorkerCommand::ListSessions { generation });
        self.overlay_focus.focus(window);
        cx.notify();
    }

    fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.overlay, OverlayState::Closed) {
            return;
        }
        let return_pane = self.overlay_return_pane.take();
        self.overlay = OverlayState::Closed;
        if let Some(pane_id) = return_pane
            && self.workspace.pane_by_id(pane_id).is_some()
        {
            self.focus_pane(pane_id, window, cx);
        } else if let Some(pane_id) = self.active_pane_id()
            && let Some(runtime) = self.runtime_for_pane(pane_id)
        {
            runtime
                .terminal
                .update(cx, |view, _| view.focus_terminal(window));
        }
        cx.notify();
    }

    fn filtered_sessions(&self, query: &str) -> Vec<SessionSummary> {
        let query = query.trim().to_ascii_lowercase();
        self.session_rows
            .iter()
            .filter(|session| {
                query.is_empty()
                    || session.title.to_ascii_lowercase().contains(&query)
                    || session.session_id.to_string().contains(&query)
            })
            .cloned()
            .collect()
    }

    fn selected_session(&self) -> Option<SessionSummary> {
        let OverlayState::Switcher {
            query, selected, ..
        } = &self.overlay
        else {
            return None;
        };
        self.filtered_sessions(query).into_iter().nth(*selected)
    }

    fn open_terminate_confirmation(&mut self) {
        let Some(session) = self.selected_session() else {
            return;
        };
        self.next_overlay_generation = self.next_overlay_generation.wrapping_add(1);
        self.overlay = OverlayState::ConfirmTerminate {
            session_id: session.session_id,
            generation: self.next_overlay_generation,
            title: tab_title(&session.title, session.session_id),
            waiting: false,
            error: None,
        };
    }

    fn activate_selected_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.selected_session() else {
            self.status = Some("no terminal session matches the filter".to_owned());
            return;
        };
        if session.lifecycle == SessionLifecycle::Exited {
            self.status = Some("the selected session has exited".to_owned());
            if let OverlayState::Switcher { error, .. } = &mut self.overlay {
                *error = Some("Exited sessions cannot be attached".to_owned());
            }
            return;
        }
        if session.control_state == SessionControlState::Controlled
            && self
                .workspace
                .pane_for_session(session.session_id)
                .is_none()
        {
            self.status = Some("the selected session is controlled elsewhere".to_owned());
            if let OverlayState::Switcher { error, .. } = &mut self.overlay {
                *error =
                    Some("Controlled elsewhere; detach it from the other client first".to_owned());
            }
            return;
        }
        if let Some(pane_id) = self.workspace.pane_for_session(session.session_id) {
            self.overlay_return_pane = None;
            self.focus_pane(pane_id, window, cx);
            self.close_overlay(window, cx);
            return;
        }
        self.request_attach_session(session.session_id, window, cx);
        self.close_overlay(window, cx);
    }

    fn confirm_termination(&mut self) {
        let OverlayState::ConfirmTerminate {
            session_id,
            generation,
            waiting,
            ..
        } = &mut self.overlay
        else {
            return;
        };
        if *waiting {
            return;
        }
        *waiting = true;
        let session_id = *session_id;
        let generation = *generation;
        if !self.worker.send_global(WorkerCommand::TerminateSession {
            session_id,
            generation,
        }) {
            *waiting = false;
            self.status = Some("unable to request session termination".to_owned());
        }
    }

    fn on_overlay_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.to_ascii_lowercase();
        let filtered_count = if let OverlayState::Switcher { query, .. } = &self.overlay {
            Some(self.filtered_sessions(query).len())
        } else {
            None
        };
        match &mut self.overlay {
            OverlayState::Closed => false,
            OverlayState::Switcher {
                query, selected, ..
            } => {
                match key.as_str() {
                    "escape" => self.close_overlay(window, cx),
                    "enter" => self.activate_selected_session(window, cx),
                    "arrowdown" | "down" => {
                        let count = filtered_count.unwrap_or_default();
                        if count > 0 {
                            *selected = (*selected + 1).min(count - 1);
                        }
                        cx.notify();
                    }
                    "arrowup" | "up" => {
                        *selected = selected.saturating_sub(1);
                        cx.notify();
                    }
                    "backspace" => {
                        query.pop();
                        *selected = 0;
                        cx.notify();
                    }
                    "delete" | "x" => self.open_terminate_confirmation(),
                    _ => {
                        if !event.keystroke.modifiers.control
                            && !event.keystroke.modifiers.alt
                            && !event.keystroke.modifiers.platform
                            && let Some(character) = event.keystroke.key_char.as_deref()
                        {
                            query.push_str(character);
                            *selected = 0;
                            cx.notify();
                        }
                    }
                }
                true
            }
            OverlayState::ConfirmTerminate { waiting, .. } => {
                match key.as_str() {
                    "escape" => self.close_overlay(window, cx),
                    "enter" if !*waiting => self.confirm_termination(),
                    _ => {}
                }
                true
            }
        }
    }

    fn dispatch_command(
        &mut self,
        command: AppCommand,
        targeted_tab: Option<TabId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match command {
            AppCommand::NewTab => self.request_new_tab(),
            AppCommand::SplitRight => self.request_split(SplitAxis::Horizontal),
            AppCommand::SplitDown => self.request_split(SplitAxis::Vertical),
            AppCommand::ClosePane => {
                if let Some(pane_id) = self.active_pane_id() {
                    self.close_pane(pane_id, window, cx);
                }
            }
            AppCommand::CloseTab => {
                if let Some(tab_id) = targeted_tab.or(self.workspace.active_tab_id()) {
                    self.close_tab(tab_id, window, cx);
                }
            }
            AppCommand::NextTab => {
                if let Some(tab_id) = self.workspace.next_tab() {
                    self.activate_tab(tab_id, window, cx);
                }
            }
            AppCommand::PreviousTab => {
                if let Some(tab_id) = self.workspace.previous_tab() {
                    self.activate_tab(tab_id, window, cx);
                }
            }
            AppCommand::FocusNextPane => self.focus_relative(1, window, cx),
            AppCommand::FocusPreviousPane => self.focus_relative(-1, window, cx),
            AppCommand::FocusPane(direction) => self.focus_directional(direction, window, cx),
            AppCommand::ResizePane(direction, step) => self.resize_active(direction, step, cx),
            AppCommand::Paste => {
                if let Some(pane_id) = self.active_pane_id()
                    && let Some(runtime) = self.runtime_for_pane(pane_id)
                {
                    runtime
                        .terminal
                        .update(cx, |view, cx| view.paste_clipboard(window, cx));
                }
            }
            AppCommand::OpenSessionSwitcher => self.open_session_switcher(window, cx),
            AppCommand::AttachSession(session_id) => {
                self.request_attach_session(session_id, window, cx);
            }
            AppCommand::DetachSession(pane_id) => self.close_pane(pane_id, window, cx),
            AppCommand::TerminateSession(session_id) => {
                self.next_overlay_generation = self.next_overlay_generation.wrapping_add(1);
                self.overlay = OverlayState::ConfirmTerminate {
                    session_id,
                    generation: self.next_overlay_generation,
                    title: tab_title("", session_id),
                    waiting: false,
                    error: None,
                };
                self.overlay_focus.focus(window);
                cx.notify();
            }
            AppCommand::CancelOverlay => self.close_overlay(window, cx),
            AppCommand::ConfirmTerminate(session_id) => {
                if let OverlayState::ConfirmTerminate {
                    session_id: current,
                    ..
                } = self.overlay
                    && current == session_id
                {
                    self.confirm_termination();
                }
            }
        }
    }

    pub(crate) fn paste_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dispatch_command(AppCommand::Paste, None, window, cx);
    }

    fn focus_relative(&mut self, direction: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.workspace.active_tab() else {
            return;
        };
        let panes = tab.pane_ids();
        if panes.len() < 2 {
            return;
        }
        let index = panes
            .iter()
            .position(|pane| *pane == tab.pane_id())
            .unwrap_or(0) as isize;
        let next = (index + direction).rem_euclid(panes.len() as isize) as usize;
        self.focus_pane(panes[next], window, cx);
    }

    fn focus_directional(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.active_pane_id() else {
            return;
        };
        let leaves = self
            .workspace
            .active_tab()
            .map(|tab| {
                tab.pane_ids()
                    .into_iter()
                    .filter_map(|pane| {
                        self.pane_bounds
                            .get(&pane)
                            .copied()
                            .map(|rect| (pane, rect))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if let Some(next) = directional_pane(&leaves, active, direction) {
            self.focus_pane(next, window, cx);
        }
    }

    fn resize_active(&mut self, direction: Direction, step: ResizeStep, cx: &mut Context<Self>) {
        if let Some(pane_id) = self.active_pane_id()
            && self
                .workspace
                .resize_pane(pane_id, direction, step.ratio_delta())
        {
            self.pane_bounds.clear();
            cx.notify();
        }
    }

    pub(crate) fn run_acceptance_action(
        &mut self,
        action: &TabAcceptanceAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            TabAcceptanceAction::NewTab => {
                self.dispatch_command(AppCommand::NewTab, None, window, cx);
            }
            TabAcceptanceAction::SplitRight => {
                self.dispatch_command(AppCommand::SplitRight, None, window, cx);
            }
            TabAcceptanceAction::SplitDown => {
                self.dispatch_command(AppCommand::SplitDown, None, window, cx);
            }
            TabAcceptanceAction::PaneNext => {
                self.dispatch_command(AppCommand::FocusNextPane, None, window, cx);
            }
            TabAcceptanceAction::PanePrevious => {
                self.dispatch_command(AppCommand::FocusPreviousPane, None, window, cx);
            }
            TabAcceptanceAction::PaneDirection(direction) => {
                self.dispatch_command(AppCommand::FocusPane(*direction), None, window, cx);
            }
            TabAcceptanceAction::Resize(direction) => {
                self.dispatch_command(
                    AppCommand::ResizePane(*direction, ResizeStep::Small),
                    None,
                    window,
                    cx,
                );
            }
            TabAcceptanceAction::NextTab => {
                self.dispatch_command(AppCommand::NextTab, None, window, cx);
            }
            TabAcceptanceAction::PreviousTab => {
                self.dispatch_command(AppCommand::PreviousTab, None, window, cx);
            }
            TabAcceptanceAction::Paste => {
                if let Some(tab_id) = self.workspace.active_tab_id()
                    && let Some(tab) = self.workspace.tab_by_id(tab_id)
                {
                    eprintln!(
                        "TERMSTEAD_TAB_PASTE_TARGET tab_id={:?} pane_id={:?} session={}",
                        tab.id(),
                        tab.pane_id(),
                        tab.session_id(),
                    );
                }
                self.dispatch_command(AppCommand::Paste, None, window, cx);
            }
            TabAcceptanceAction::ClosePane => {
                self.dispatch_command(AppCommand::ClosePane, None, window, cx);
            }
            TabAcceptanceAction::CloseIndex(index) => {
                let tab_id = self.workspace.tab_ids().get(*index).copied();
                self.dispatch_command(AppCommand::CloseTab, tab_id, window, cx);
            }
            TabAcceptanceAction::Send { index, text } => {
                if let Some(pane_id) = self.workspace.tabs.get(*index).map(TabState::pane_id) {
                    let _ = self.worker.send(pane_id, WorkerCommand::Text(text.clone()));
                }
            }
            TabAcceptanceAction::SendPane { index, text } => {
                if let Some(pane_id) = self.active_tab_pane_at(*index) {
                    let _ = self.worker.send(pane_id, WorkerCommand::Text(text.clone()));
                }
            }
            TabAcceptanceAction::Wait(_)
            | TabAcceptanceAction::Dump(_)
            | TabAcceptanceAction::Exit => {}
        }
        eprintln!("TERMSTEAD_TAB_ACTION action={action:?}");
    }

    fn active_tab_pane_at(&self, index: usize) -> Option<PaneId> {
        self.workspace.active_tab()?.pane_ids().get(index).copied()
    }

    pub(crate) fn acceptance_dump(&self, label: &str, cx: &mut Context<Self>) {
        eprintln!(
            "TERMSTEAD_TAB_STATE label={label} tabs={} active_tab={:?} pending_tabs={} pending_splits={} runtimes={}",
            self.workspace.tabs.len(),
            self.workspace.active_tab_id(),
            self.pending_tabs.len(),
            self.pending_splits.len(),
            self.runtimes.len(),
        );
        for (index, tab) in self.workspace.tabs.iter().enumerate() {
            eprintln!(
                "TERMSTEAD_TAB index={index} tab_id={:?} active_pane={:?} panes={} title={:?}",
                tab.id(),
                tab.pane_id(),
                tab.pane_ids().len(),
                tab.title(),
            );
            for (pane_index, pane_id) in tab.pane_ids().into_iter().enumerate() {
                let Some(runtime) = self
                    .runtimes
                    .get(&tab.id())
                    .and_then(|tab| tab.panes.get(&pane_id))
                else {
                    eprintln!(
                        "TERMSTEAD_PANE index={pane_index} pane_id={pane_id:?} runtime=missing"
                    );
                    continue;
                };
                let (visible, revision, size) = runtime
                    .terminal
                    .read_with(cx, |view, _| view.acceptance_state());
                let metrics: TabAcceptanceMetrics = self.benchmark.counters.pane_snapshot(pane_id);
                eprintln!(
                    "TERMSTEAD_PANE index={pane_index} pane_id={pane_id:?} session={} visible={} revision={} columns={} rows={} paints={} row_rebuilds={} model_updates={} cursor_invalidations={} snapshot_requests={} delta_requests={} delta_responses={} snapshot_applications={} delta_applications={} ui_notifications={} ui_wakes={}",
                    runtime.session_id,
                    visible,
                    revision.0,
                    size.columns,
                    size.rows,
                    metrics.terminal_canvas_paints,
                    metrics.row_cache_rebuilds,
                    metrics.model_updates,
                    metrics.cursor_only_invalidations,
                    metrics.snapshot_requests,
                    metrics.ipc_delta_requests,
                    metrics.ipc_delta_responses,
                    metrics.snapshot_applications,
                    metrics.delta_applications,
                    metrics.ipc_ui_notifications,
                    metrics.ui_pump_wakes,
                );
            }
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.on_overlay_key_down(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        let sample = key_sample(
            &event.keystroke.key,
            event.keystroke.modifiers,
            event.is_held,
        );
        let availability = self.command_availability();
        if CommandRouter::matching_command(&sample, availability).is_some() {
            self.consumed_key = Some(sample.key.to_ascii_lowercase());
            if let Some(command) = CommandRouter::command_for_key(&sample, availability) {
                self.dispatch_command(command, None, window, cx);
            }
            cx.stop_propagation();
        }
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.overlay, OverlayState::Closed) {
            cx.stop_propagation();
            return;
        }
        let key = event.keystroke.key.to_ascii_lowercase();
        if CommandRouter::release_is_consumed(&key)
            && self.consumed_key.as_deref() == Some(key.as_str())
        {
            self.consumed_key = None;
            cx.stop_propagation();
        }
    }

    fn command_availability(&self) -> CommandAvailability {
        CommandAvailability {
            has_active_tab: self.workspace.active_tab_id().is_some(),
            has_multiple_tabs: self.workspace.tab_ids().len() > 1,
            has_active_pane: self.active_pane_id().is_some(),
            has_multiple_panes: self
                .workspace
                .active_tab()
                .is_some_and(|tab| tab.pane_ids().len() > 1),
        }
    }

    fn active_pane_id(&self) -> Option<PaneId> {
        self.workspace.active_pane_id()
    }

    fn runtime_for_pane(&mut self, pane_id: PaneId) -> Option<&mut PaneRuntime> {
        self.runtimes
            .values_mut()
            .find_map(|runtime| runtime.panes.get_mut(&pane_id))
    }

    pub(super) fn active_terminal_entity(&self) -> Option<Entity<TermsteadView>> {
        let pane_id = self.active_pane_id()?;
        self.workspace
            .active_tab_id()
            .and_then(|tab_id| self.runtimes.get(&tab_id))
            .and_then(|runtime| runtime.panes.get(&pane_id))
            .map(|runtime| runtime.terminal.clone())
    }

    fn render_tab_bar(&self, shell: Entity<Self>) -> impl IntoElement {
        let active = self.workspace.active_tab_id();
        let mut bar = div()
            .h(px(30.0))
            .w_full()
            .flex()
            .items_center()
            .bg(rgb(0x151b22))
            .text_size(px(13.0));
        for tab in &self.workspace.tabs {
            let tab_id = tab.id();
            let selected = active == Some(tab_id);
            let title = tab.title().to_owned();
            let shell_for_tab = shell.clone();
            let mut item = div()
                .id(SharedString::from(format!("tab-{}", tab_id.short())))
                .h(px(26.0))
                .flex()
                .items_center()
                .px(px(8.0))
                .on_click(move |_, window, cx| {
                    shell_for_tab.update(cx, |shell, cx| shell.activate_tab(tab_id, window, cx));
                });
            item = if selected {
                item.bg(rgb(0x273241)).text_color(rgb(0xf1f5f9))
            } else {
                item.text_color(rgb(0xa8b3c2))
            };
            let close_shell = shell.clone();
            let close = div()
                .id(SharedString::from(format!("tab-close-{}", tab_id.short())))
                .px(px(4.0))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    close_shell.update(cx, |shell, cx| {
                        shell.dispatch_command(AppCommand::CloseTab, Some(tab_id), window, cx);
                    });
                })
                .child("×");
            item = item.child(div().flex_1().child(title)).child(close);
            bar = bar.child(item);
        }
        let new_shell = shell.clone();
        bar.child(
            div()
                .id("new-tab")
                .h(px(26.0))
                .px(px(9.0))
                .flex()
                .items_center()
                .text_color(rgb(0xcbd5e1))
                .on_click(move |_, window, cx| {
                    new_shell.update(cx, |shell, cx| {
                        shell.dispatch_command(AppCommand::NewTab, None, window, cx);
                    });
                })
                .child("+")
                .into_any_element(),
        )
    }

    fn session_status(&self, session: &SessionSummary) -> &'static str {
        if self
            .workspace
            .pane_for_session(session.session_id)
            .is_some()
        {
            "Open here"
        } else if session.lifecycle == SessionLifecycle::Exited {
            "Exited"
        } else if session.control_state == SessionControlState::Controlled {
            "Controlled elsewhere"
        } else if session.control_state == SessionControlState::Observed {
            "Attached elsewhere"
        } else {
            "Available"
        }
    }

    fn render_overlay(&self, shell: Entity<Self>) -> Option<AnyElement> {
        let overlay = match &self.overlay {
            OverlayState::Closed => return None,
            OverlayState::Switcher {
                query,
                selected,
                loading,
                error,
                ..
            } => {
                let sessions = self.filtered_sessions(query);
                let mut rows = div().w_full().flex().flex_col().gap_1();
                if *loading && sessions.is_empty() {
                    rows = rows.child(div().text_color(rgb(0xa8b3c2)).child("Loading sessions…"));
                } else if sessions.is_empty() {
                    rows = rows.child(
                        div()
                            .text_color(rgb(0xa8b3c2))
                            .child("No existing sessions match this filter"),
                    );
                } else {
                    for (index, session) in sessions.iter().enumerate() {
                        let session_id = session.session_id;
                        let selected_row = index == *selected;
                        let title = tab_title(&session.title, session_id);
                        let detail = format!("{} · {}", self.session_status(session), session_id);
                        let row_shell = shell.clone();
                        let row = div()
                            .id(SharedString::from(format!("session-{}", session_id)))
                            .w_full()
                            .p_2()
                            .rounded_sm()
                            .cursor_pointer()
                            .on_click(move |_, window, cx| {
                                row_shell.update(cx, |shell, cx| {
                                    shell.activate_session_by_id(session_id, window, cx);
                                    shell.close_overlay(window, cx);
                                });
                            })
                            .child(div().text_color(rgb(0xf1f5f9)).child(title))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(rgb(0x94a3b8))
                                    .child(detail),
                            );
                        rows = rows.child(if selected_row {
                            row.bg(rgb(0x273241))
                        } else {
                            row
                        });
                    }
                }
                let message = error.clone().unwrap_or_else(|| {
                    "Enter attach · ↑/↓ select · type to filter · Delete terminate · Esc close"
                        .to_owned()
                });
                div()
                    .w(px(640.0))
                    .overflow_hidden()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(0x475569))
                    .bg(rgb(0x111827))
                    .p_3()
                    .child(
                        div()
                            .text_size(px(18.0))
                            .text_color(rgb(0xf8fafc))
                            .child("Open terminal session"),
                    )
                    .child(div().mt_2().mb_2().text_color(rgb(0x93c5fd)).child(
                        if query.is_empty() {
                            "Type to filter by title or session id".to_owned()
                        } else {
                            format!("Filter: {query}")
                        },
                    ))
                    .child(rows)
                    .child(
                        div()
                            .mt_2()
                            .text_size(px(12.0))
                            .text_color(rgb(0xfbbf24))
                            .child(message),
                    )
            }
            OverlayState::ConfirmTerminate {
                title,
                waiting,
                error,
                ..
            } => {
                let message = error.clone().unwrap_or_else(|| {
                    if *waiting {
                        "Waiting for terminald to confirm exit…".to_owned()
                    } else {
                        "This permanently terminates the daemon-owned session.".to_owned()
                    }
                });
                div()
                    .w(px(520.0))
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(0x7f1d1d))
                    .bg(rgb(0x1f1111))
                    .p_4()
                    .child(
                        div()
                            .text_size(px(18.0))
                            .text_color(rgb(0xfef2f2))
                            .child("Terminate terminal session?"),
                    )
                    .child(div().mt_2().text_color(rgb(0xfca5a5)).child(title.clone()))
                    .child(
                        div()
                            .mt_2()
                            .text_size(px(12.0))
                            .text_color(rgb(0xfbbf24))
                            .child(message),
                    )
                    .child(div().mt_3().text_color(rgb(0xe2e8f0)).child(if *waiting {
                        "Escape cancels the overlay".to_owned()
                    } else {
                        "Enter confirms · Escape cancels".to_owned()
                    }))
            }
        };
        Some(
            div()
                .size_full()
                .absolute()
                .top_0()
                .left_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgb(0x020617))
                .track_focus(&self.overlay_focus)
                .child(overlay)
                .into_any_element(),
        )
    }

    fn update_layout(&mut self, window: &Window, cx: &Context<Self>) {
        let Some(tab) = self.workspace.active_tab() else {
            self.pane_bounds.clear();
            return;
        };
        let (cell_width, cell_height) = self
            .runtimes
            .get(&tab.id())
            .and_then(|runtime| runtime.panes.values().next())
            .and_then(|pane| pane.terminal.read_with(cx, |view, _| view.cell_metrics()))
            .unwrap_or((8.0, 16.0));
        let viewport = window.viewport_size();
        let bounds = PaneRect::new(
            0.0,
            30.0,
            f32::from(viewport.width),
            (f32::from(viewport.height) - 30.0).max(1.0),
        );
        let (min_width, min_height) = pane_minimums(cell_width, cell_height);
        self.pane_bounds = layout_panes(tab.root(), bounds, min_width, min_height, PANE_SEPARATOR)
            .into_iter()
            .collect();
    }

    #[allow(clippy::too_many_arguments)]
    fn render_node(
        &self,
        node: &PaneNode,
        tab_id: TabId,
        shell: Entity<Self>,
        bounds: PaneRect,
        min_width: f32,
        min_height: f32,
        separator: f32,
    ) -> AnyElement {
        match node {
            PaneNode::Leaf(pane_id) => {
                let Some(runtime) = self
                    .runtimes
                    .get(&tab_id)
                    .and_then(|runtime| runtime.panes.get(pane_id))
                else {
                    return div().size_full().into_any_element();
                };
                let active = self
                    .workspace
                    .tab_by_id(tab_id)
                    .is_some_and(|tab| tab.pane_id() == *pane_id);
                let pane_shell = shell.clone();
                let pane = *pane_id;
                let mut wrapper = div()
                    .id(SharedString::from(format!("pane-{}", pane.short())))
                    .size_full()
                    .on_click(move |_, window, cx| {
                        pane_shell.update(cx, |shell, cx| shell.focus_pane(pane, window, cx));
                    });
                wrapper = if active {
                    wrapper.border_1().border_color(rgb(0x60a5fa))
                } else {
                    wrapper.border_1().border_color(rgb(0x1f2937))
                };
                wrapper.child(runtime.terminal.clone()).into_any_element()
            }
            PaneNode::Split {
                id,
                axis,
                ratio,
                first,
                second,
            } => {
                let (first_bounds, second_bounds, ratio) =
                    model::split_rect(bounds, *axis, *ratio, min_width, min_height, separator);
                let first_element = self.render_node(
                    first,
                    tab_id,
                    shell.clone(),
                    first_bounds,
                    min_width,
                    min_height,
                    separator,
                );
                let second_element = self.render_node(
                    second,
                    tab_id,
                    shell,
                    second_bounds,
                    min_width,
                    min_height,
                    separator,
                );
                let first_wrapper = div()
                    .id(SharedString::from(format!("split-{}-first", id.short())))
                    .flex_basis(relative(ratio))
                    .flex_grow()
                    .flex_shrink_0()
                    .size_full()
                    .child(first_element);
                let second_wrapper = div()
                    .id(SharedString::from(format!("split-{}-second", id.short())))
                    .flex_basis(relative(1.0 - ratio))
                    .flex_grow()
                    .flex_shrink_0()
                    .size_full()
                    .child(second_element);
                let mut container = div()
                    .id(SharedString::from(format!("split-{}", id.short())))
                    .size_full()
                    .flex();
                container = match axis {
                    SplitAxis::Horizontal => container
                        .flex_row()
                        .child(first_wrapper.border_r_1().border_color(rgb(0x334155))),
                    SplitAxis::Vertical => container
                        .flex_col()
                        .child(first_wrapper.border_b_1().border_color(rgb(0x334155))),
                };
                container.child(second_wrapper).into_any_element()
            }
        }
    }
}

impl Render for WindowShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.update_layout(window, cx);
        let shell = cx.entity();
        if let Some(tab) = self.workspace.active_tab() {
            window.set_window_title(tab.title());
        }
        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            .capture_key_down(cx.listener(Self::on_key_down))
            .capture_key_up(cx.listener(Self::on_key_up))
            .child(self.render_tab_bar(shell.clone()));
        if let Some(tab) = self.workspace.active_tab() {
            let (cell_width, cell_height) = self
                .runtimes
                .get(&tab.id())
                .and_then(|runtime| runtime.panes.values().next())
                .and_then(|pane| pane.terminal.read_with(cx, |view, _| view.cell_metrics()))
                .unwrap_or((8.0, 16.0));
            let viewport = window.viewport_size();
            let bounds = PaneRect::new(
                0.0,
                30.0,
                f32::from(viewport.width),
                (f32::from(viewport.height) - 30.0).max(1.0),
            );
            let (min_width, min_height) = pane_minimums(cell_width, cell_height);
            let content = self.render_node(
                tab.root(),
                tab.id(),
                shell.clone(),
                bounds,
                min_width,
                min_height,
                PANE_SEPARATOR,
            );
            root = root.child(div().flex_1().size_full().child(content));
        } else {
            let message = self
                .status
                .as_deref()
                .unwrap_or("No terminal open — press Ctrl+Shift+T or click +");
            let new_shell = shell.clone();
            let sessions_shell = shell.clone();
            root = root.child(
                div()
                    .flex_1()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(0x0f141a))
                    .text_color(rgb(0xa8b3c2))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_3()
                            .child(message.to_owned())
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id("empty-new-terminal")
                                            .px(px(12.0))
                                            .py(px(6.0))
                                            .rounded_sm()
                                            .bg(rgb(0x273241))
                                            .text_color(rgb(0xf1f5f9))
                                            .cursor_pointer()
                                            .on_click(move |_, window, cx| {
                                                new_shell.update(cx, |shell, cx| {
                                                    shell.dispatch_command(
                                                        AppCommand::NewTab,
                                                        None,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            })
                                            .child("New Terminal"),
                                    )
                                    .child(
                                        div()
                                            .id("empty-existing-sessions")
                                            .px(px(12.0))
                                            .py(px(6.0))
                                            .rounded_sm()
                                            .border_1()
                                            .border_color(rgb(0x475569))
                                            .text_color(rgb(0xe2e8f0))
                                            .cursor_pointer()
                                            .on_click(move |_, window, cx| {
                                                sessions_shell.update(cx, |shell, cx| {
                                                    shell.dispatch_command(
                                                        AppCommand::OpenSessionSwitcher,
                                                        None,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            })
                                            .child("Existing Sessions"),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(rgb(0x94a3b8))
                                    .child("Ctrl+Shift+Space opens the session switcher"),
                            ),
                    ),
            );
        }
        if let Some(overlay) = self.render_overlay(shell.clone()) {
            root = root.child(overlay);
        }
        root
    }
}

fn update_pane_id(update: &WorkerUpdate) -> Option<PaneId> {
    match update {
        WorkerUpdate::Snapshot { pane_id, .. }
        | WorkerUpdate::Deltas { pane_id, .. }
        | WorkerUpdate::Error { pane_id, .. } => Some(*pane_id),
        WorkerUpdate::Disconnected { pane_id, .. } => *pane_id,
        WorkerUpdate::BindingReady { pane_id, .. }
        | WorkerUpdate::Title { pane_id, .. }
        | WorkerUpdate::BindingFailed { pane_id, .. } => Some(*pane_id),
        WorkerUpdate::SessionList { .. }
        | WorkerUpdate::SessionTerminated { .. }
        | WorkerUpdate::SessionActionFailed { .. } => None,
    }
}

fn tab_title(title: &str, session_id: SessionId) -> String {
    if title.trim().is_empty() {
        let short = session_id.to_string();
        short[..short.len().min(8)].to_owned()
    } else {
        title.chars().take(32).collect()
    }
}

fn switcher_accepts_discovery_generation(overlay: &OverlayState, generation: u64) -> bool {
    matches!(
        overlay,
        OverlayState::Switcher {
            generation: current,
            ..
        } if *current == generation
    )
}

fn key_sample(key: &str, modifiers: gpui::Modifiers, held: bool) -> KeySample {
    KeySample {
        key: key.to_owned(),
        modifiers: ModifierSet {
            control: modifiers.control,
            shift: modifiers.shift,
            alt: modifiers.alt,
            platform: modifiers.platform,
            function: modifiers.function,
        },
        held,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_title_prefers_terminal_title_and_falls_back_to_session_identity() {
        let session = SessionId([0xab; 16]);
        assert_eq!(tab_title("bash", session), "bash");
        assert_eq!(tab_title("", session), "abababab");
        assert_eq!(tab_title("   ", session), "abababab");
    }

    #[test]
    fn disconnected_updates_can_be_global_without_inventing_a_pane_identity() {
        let update = WorkerUpdate::Disconnected {
            pane_id: None,
            error: "closed".to_owned(),
        };
        assert_eq!(update_pane_id(&update), None);
    }

    #[test]
    fn stale_discovery_generation_cannot_replace_a_reopened_switcher_result() {
        let current_generation = 2;
        let stale_generation = 1;
        let overlay = OverlayState::Switcher {
            query: String::new(),
            selected: 0,
            generation: current_generation,
            loading: true,
            error: None,
        };

        assert!(switcher_accepts_discovery_generation(
            &overlay,
            current_generation
        ));
        assert!(!switcher_accepts_discovery_generation(
            &overlay,
            stale_generation
        ));
    }
}
