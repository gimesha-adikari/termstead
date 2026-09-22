pub mod model;

use std::time::Instant;

use gpui::{AppContext, Context, Entity, IntoElement, Render, Window};
use terminal_core::FullSnapshot;

use super::{AppArgs, BenchmarkConfig, TermsteadView, WorkerHandle};
use model::{PaneId, WorkspaceState};

pub struct WindowShell {
    workspace: WorkspaceState,
    terminal: Entity<TermsteadView>,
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
        let title = snapshot.title.clone();
        let terminal = cx.new(|cx| {
            TermsteadView::new(snapshot, worker, args, benchmark, started, window, cx)
                .expect("validated initial terminal snapshot")
        });
        Self {
            workspace: WorkspaceState::new_single_with_pane(pane_id, session_id, title),
            terminal,
        }
    }

    pub(super) fn terminal_entity(&self) -> Entity<TermsteadView> {
        self.terminal.clone()
    }
}

impl Render for WindowShell {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // The model is deliberately consulted without creating a second visual
        // tree. The existing terminal entity remains the only visible child.
        let _active_pane = self.workspace.active_pane();
        self.terminal.clone()
    }
}
