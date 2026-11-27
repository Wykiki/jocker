use std::sync::Arc;

use jocker_lib::{
    Pid,
    common::{Process, ProcessState as JockerProcessState},
    event::{JockerAction, JockerEvent, SendOrLog},
};
use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Rect},
    widgets::{Block, Cell, HighlightSpacing, Row, StatefulWidget, Table, TableState},
};
use tokio::sync::{
    RwLock,
    broadcast::{self, Sender},
    mpsc,
};
use tracing::trace;

use crate::ui::{
    JockerWidgetState,
    event::{ActiveWidgetEvent, UiEvent},
};

#[derive(Debug, Default)]
struct UiProcess {
    name: String,
    state: JockerProcessState,
    pid: Option<Pid>,
    selected: bool,
}

impl UiProcess {
    fn toggle_selected(&mut self) {
        self.selected = !self.selected;
    }
}

impl From<Process> for UiProcess {
    fn from(value: Process) -> Self {
        Self {
            name: value.name,
            state: value.state,
            pid: value.pid,
            selected: false,
        }
    }
}

impl From<&UiProcess> for Row<'_> {
    fn from(process: &UiProcess) -> Self {
        Row::new(vec![
            if process.selected {
                '>'.to_string()
            } else {
                ' '.to_string()
            },
            process.name.clone(),
            process.state.to_string(),
            process.pid.map(|v| v.to_string()).unwrap_or_default(),
        ])
    }
}

#[derive(Debug, Default)]
pub(super) struct ProcessState {
    processes: Vec<UiProcess>,
    table_state: TableState,
    active: bool,
}

impl ProcessState {
    pub(super) fn spawn(
        self,
        jocker_action_tx: &mpsc::Sender<JockerAction>,
        event_tx: Sender<UiEvent>,
    ) -> Arc<RwLock<Self>> {
        let state: Arc<RwLock<ProcessState>> = Arc::new(RwLock::new(Self {
            active: true,
            ..Default::default()
        }));
        tokio::spawn(Self::handle_event(
            state.clone(),
            jocker_action_tx.clone(),
            event_tx,
        ));
        state
    }

    async fn handle_event(
        state: Arc<RwLock<ProcessState>>,
        jocker_action_tx: mpsc::Sender<JockerAction>,
        event_tx: broadcast::Sender<UiEvent>,
    ) {
        let mut event_rx = event_tx.subscribe();
        Self::fetch_processes(&jocker_action_tx).await;
        while let Ok(event) = event_rx.recv().await {
            let produced_event = match event {
                UiEvent::JockerEvent(jocker_event) => {
                    let mut state = state.write().await;
                    match jocker_event {
                        JockerEvent::ProcessList(processes) => {
                            Self::set_process_list(&mut state, processes)
                        }
                        JockerEvent::ProcessStateChange((process, process_state)) => {
                            Self::set_process_status(&mut state, process, process_state)
                        }
                        JockerEvent::StackChange(_stack) => {
                            Self::fetch_processes(&jocker_action_tx).await
                        }
                        _ => None,
                    }
                }
                UiEvent::ActiveWidget(active_event) if state.read().await.active => {
                    let mut state = state.write().await;
                    match active_event {
                        ActiveWidgetEvent::Down => Some(Self::scroll_down(&mut state.table_state)),
                        ActiveWidgetEvent::Up => Some(Self::scroll_up(&mut state.table_state)),
                        ActiveWidgetEvent::Select => Some(Self::toggle_select(&mut state)),
                    }
                }
                UiEvent::RestartProcesses => {
                    let mut state = state.write().await;
                    Some(Self::restart_selected(&mut state))
                }
                UiEvent::SelectProcessWidget => {
                    state.write().await.active = true;
                    Some(UiEvent::RenderNeeded)
                }
                UiEvent::SelectStackWidget => {
                    state.write().await.active = false;
                    Some(UiEvent::RenderNeeded)
                }
                UiEvent::StartProcesses => {
                    let mut state = state.write().await;
                    Some(Self::start_selected(&mut state))
                }
                UiEvent::StopProcesses => {
                    let mut state = state.write().await;
                    Some(Self::stop_selected(&mut state))
                }
                _ => None,
            };
            if let Some(event) = produced_event {
                event_tx.send_or_log(event).await;
            }
        }
    }

    async fn fetch_processes(jocker_action_tx: &mpsc::Sender<JockerAction>) -> Option<UiEvent> {
        jocker_action_tx
            .send_or_log(JockerAction::ProcessFilter(vec![]))
            .await;
        None
    }

    fn get_selected_processes(state: &mut ProcessState) -> Vec<String> {
        state
            .processes
            .iter()
            .filter(|process| process.selected)
            .map(|process| process.name.clone())
            .collect()
    }

    fn restart_selected(state: &mut ProcessState) -> UiEvent {
        trace!("ProcessWidget::restart_selected");
        let selected_processes = Self::get_selected_processes(state);
        UiEvent::JockerAction(JockerAction::Restart(selected_processes))
    }

    fn scroll_down(table_state: &mut TableState) -> UiEvent {
        table_state.scroll_down_by(1);
        UiEvent::RenderNeeded
    }

    fn scroll_up(table_state: &mut TableState) -> UiEvent {
        table_state.scroll_up_by(1);
        UiEvent::RenderNeeded
    }

    fn set_process_list(
        process_state: &mut ProcessState,
        processes: Vec<Process>,
    ) -> Option<UiEvent> {
        trace!("ProcessWidget::set_process_list");
        let processes = processes
            .into_iter()
            .map(UiProcess::from)
            .collect::<Vec<_>>();
        process_state.processes = processes;
        if !process_state.processes.is_empty() {
            process_state.table_state.select(Some(0));
        }
        Some(UiEvent::RenderNeeded)
    }

    fn set_process_status(
        process_state: &mut ProcessState,
        process: String,
        status: JockerProcessState,
    ) -> Option<UiEvent> {
        process_state
            .processes
            .binary_search_by(|v| v.name.cmp(&process))
            .ok()
            .map(|i| {
                process_state.processes[i].state = status;
                UiEvent::RenderNeeded
            })
    }

    fn start_selected(state: &mut ProcessState) -> UiEvent {
        trace!("ProcessWidget::start_selected");
        let selected_processes = Self::get_selected_processes(state);
        UiEvent::JockerAction(JockerAction::Start(selected_processes))
    }

    fn stop_selected(state: &mut ProcessState) -> UiEvent {
        trace!("ProcessWidget::stop_selected");
        let selected_processes = Self::get_selected_processes(state);
        UiEvent::JockerAction(JockerAction::Stop(selected_processes))
    }

    fn toggle_select(state: &mut ProcessState) -> UiEvent {
        trace!("ProcessWidget::toggle_select");
        if let Some(index) = state.table_state.selected() {
            let processes_len = state.processes.len();
            state.processes[index % processes_len].toggle_selected();
        }
        let selected_processes = Self::get_selected_processes(state);
        UiEvent::SelectedProcesses(selected_processes)
    }
}

impl JockerWidgetState for ProcessState {
    fn is_active(&self) -> bool {
        self.active
    }
}

#[derive(Default)]
pub(super) struct ProcessWidget {}

impl StatefulWidget for &ProcessWidget {
    type State = ProcessState;

    fn render(self, area: Rect, buf: &mut Buffer, state: &mut Self::State) {
        trace!("render ProcessWidget");
        // a block with a right aligned title with the loading state on the right
        let block = Block::bordered()
            .title("[1] Processes")
            .style(state.block_border_style());

        // a table with the list of pull requests
        let header = Row::new(vec![
            Cell::from(""),
            Cell::from("Process"),
            Cell::from("State"),
            Cell::from("PID"),
        ]);
        let widths = [
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(8),
            Constraint::Max(10),
        ];
        let table = Table::new(state.processes.iter(), widths)
            .block(block)
            .header(header)
            .highlight_spacing(HighlightSpacing::Always)
            .row_highlight_style(state.table_row_highlight_style());

        StatefulWidget::render(table, area, buf, &mut state.table_state);
    }
}
