use std::sync::Arc;

use jocker_lib::event::{JockerAction, JockerEvent};
use jocker_lib::{common::Stack, event::SendOrLog};
use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Rect},
    widgets::{Block, HighlightSpacing, Row, StatefulWidget, Table, TableState},
};
use tokio::sync::mpsc;
use tokio::sync::{
    RwLock,
    broadcast::{self},
};
use tracing::trace;

use crate::ui::{
    JockerWidgetState,
    event::{ActiveWidgetEvent, UiEvent},
};

#[derive(Debug, Default)]
struct UiStack {
    name: String,
    selected: bool,
}

impl UiStack {
    fn toggle_selected(&mut self) {
        self.selected = !self.selected;
    }
}

impl From<Stack> for UiStack {
    fn from(value: Stack) -> Self {
        Self {
            name: value.name,
            selected: false,
        }
    }
}

impl From<&UiStack> for Row<'_> {
    fn from(stack: &UiStack) -> Self {
        Row::new(vec![
            if stack.selected {
                '>'.to_string()
            } else {
                ' '.to_string()
            },
            stack.name.clone(),
        ])
    }
}

#[derive(Debug, Default)]
pub(super) struct StackState {
    stacks: Vec<UiStack>,
    table_state: TableState,
    active: bool,
}

impl StackState {
    pub(super) fn spawn(
        self,
        jocker_action_tx: &mpsc::Sender<JockerAction>,
        event_tx: broadcast::Sender<UiEvent>,
    ) -> Arc<RwLock<Self>> {
        let state: Arc<RwLock<StackState>> = Default::default();
        tokio::spawn(Self::handle_event(
            state.clone(),
            jocker_action_tx.clone(),
            event_tx,
        ));
        state
    }

    async fn handle_event(
        state: Arc<RwLock<StackState>>,
        jocker_action_tx: mpsc::Sender<JockerAction>,
        event_tx: broadcast::Sender<UiEvent>,
    ) {
        let mut event_rx = event_tx.subscribe();
        Self::fetch_stacks(&jocker_action_tx).await;
        while let Ok(event) = event_rx.recv().await {
            let produced_event = match event {
                UiEvent::JockerEvent(jocker_event) => {
                    let mut state = state.write().await;
                    match jocker_event {
                        JockerEvent::StackList(stacks) => Self::set_stack_list(&mut state, stacks),
                        JockerEvent::StackChange(_stack) => Some(UiEvent::RenderNeeded), // TODO: Maybe have color change for visual feedback ?
                        _ => None,
                    }
                }
                UiEvent::ActiveWidget(active_event) if state.read().await.active => {
                    let mut state = state.write().await;
                    match active_event {
                        ActiveWidgetEvent::Down => Some(Self::scroll_down(&mut state.table_state)),
                        ActiveWidgetEvent::Up => Some(Self::scroll_up(&mut state.table_state)),
                        ActiveWidgetEvent::Select => {
                            Some(Self::toggle_select(&mut state, &jocker_action_tx).await)
                        }
                    }
                }
                UiEvent::SelectProcessWidget => {
                    state.write().await.active = false;
                    Some(UiEvent::RenderNeeded)
                }
                UiEvent::SelectStackWidget => {
                    state.write().await.active = true;
                    Some(UiEvent::RenderNeeded)
                }
                _ => None,
            };
            if let Some(event) = produced_event {
                event_tx.send_or_log(event).await;
            }
        }
    }

    async fn fetch_stacks(jocker_action_tx: &mpsc::Sender<JockerAction>) -> Option<UiEvent> {
        jocker_action_tx.send_or_log(JockerAction::StackList).await;
        None
    }

    fn scroll_down(table_state: &mut TableState) -> UiEvent {
        table_state.scroll_down_by(1);
        UiEvent::RenderNeeded
    }

    fn scroll_up(table_state: &mut TableState) -> UiEvent {
        table_state.scroll_up_by(1);
        UiEvent::RenderNeeded
    }

    fn set_stack_list(stack_state: &mut StackState, stacks: Vec<Stack>) -> Option<UiEvent> {
        trace!("StackWidget::set_stack_list");
        let stacks = stacks.into_iter().map(UiStack::from).collect::<Vec<_>>();
        stack_state.stacks = stacks;
        if !stack_state.stacks.is_empty() {
            stack_state.table_state.select(Some(0));
        }
        Some(UiEvent::RenderNeeded)
    }

    async fn toggle_select(
        state: &mut StackState,
        jocker_action_tx: &mpsc::Sender<JockerAction>,
    ) -> UiEvent {
        trace!("StackWidget::toggle_select");
        if let Some(index) = state.table_state.selected() {
            // Disable existing stacks
            for stack in &mut state.stacks {
                stack.selected = false;
            }
            let stacks_len = state.stacks.len();
            state.stacks[index % stacks_len].toggle_selected();
        }
        let selected_stack = state
            .stacks
            .iter()
            .filter(|stack| stack.selected)
            .map(|stack| stack.name.clone())
            .collect();

        jocker_action_tx
            .send_or_log(JockerAction::StackSetCurrent(selected_stack))
            .await;
        UiEvent::RenderNeeded
    }
}

impl JockerWidgetState for StackState {
    fn is_active(&self) -> bool {
        self.active
    }
}

#[derive(Clone, Default)]
pub(super) struct StackWidget {}

impl StackWidget {}

impl StatefulWidget for &StackWidget {
    type State = StackState;

    fn render(self, area: Rect, buf: &mut Buffer, state: &mut Self::State) {
        trace!("render StackWidget");
        // a block with a right aligned title with the loading state on the right
        let block = Block::bordered()
            .title("[2] Stacks")
            .style(state.block_border_style());

        // a table with the list of pull requests
        let rows = state.stacks.iter();
        let widths = [Constraint::Length(1), Constraint::Fill(1)];
        let table = Table::new(rows, widths)
            .block(block)
            .highlight_spacing(HighlightSpacing::Always)
            .row_highlight_style(state.table_row_highlight_style());
        StatefulWidget::render(table, area, buf, &mut state.table_state);
    }
}
