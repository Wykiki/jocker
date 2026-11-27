use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
};

use jocker_lib::logs::{LogLine, LogsArgs};
use jocker_lib::{
    common::{Process, ProcessState},
    event::{JockerAction, JockerEvent, SendOrLog as _},
    types::ProcessName,
};
use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Rect},
    widgets::{Block, HighlightSpacing, Row, StatefulWidget, Table, TableState},
};
use tokio::{
    sync::{
        RwLock,
        broadcast::{self, Sender},
        mpsc,
    },
    task::JoinHandle,
};
use tracing::{error, trace, warn};

use crate::ui::{JockerWidgetState, event::UiEvent};

#[derive(Debug, Default)]
struct UiLogLine {
    process: String,
    line: String,
}

impl From<LogLine> for UiLogLine {
    fn from(value: LogLine) -> Self {
        Self {
            process: value.process,
            line: value.line,
        }
    }
}

impl From<&UiLogLine> for Row<'_> {
    fn from(log_line: &UiLogLine) -> Self {
        Row::new(vec![log_line.process.clone(), log_line.line.clone()])
    }
}

#[derive(Debug, Default)]
pub(super) struct LogState {
    table_state: TableState,
    logs: VecDeque<UiLogLine>,
    active: bool,
    log_handle: Option<JoinHandle<()>>,
    selected_processes: Vec<String>,
    processes_by_pid: BTreeMap<usize, ProcessName>,
}

impl LogState {
    pub(super) async fn spawn(
        self,
        jocker_action_tx: &mpsc::Sender<JockerAction>,
        event_tx: Sender<UiEvent>,
    ) -> Arc<RwLock<Self>> {
        trace!("LogWidget::new");
        let log_handle = tokio::spawn(Self::fetch_logs(jocker_action_tx.clone(), vec![]));
        let state: Arc<RwLock<LogState>> = Default::default();
        state.write().await.log_handle = Some(log_handle);

        tokio::spawn(Self::handle_event(
            state.clone(),
            jocker_action_tx.clone(),
            event_tx.clone(),
        ));
        state
    }

    async fn fetch_logs(jocker_action_tx: mpsc::Sender<JockerAction>, processes: Vec<String>) {
        trace!("LogWidget::fetch_logs");

        jocker_action_tx
            .send_or_log(JockerAction::Log(LogsArgs {
                follow: true,
                process_prefix: false,
                tail: false,
                processes,
            }))
            .await;
        trace!("LogWidget::fetch_logs end");
    }

    fn update_logs(state: &mut LogState, logs_by_pid: BTreeMap<usize, Vec<u8>>) -> UiEvent {
        for (pid, log_bytes) in logs_by_pid {
            let str = match String::from_utf8(log_bytes) {
                Ok(str) => str,
                Err(e) => {
                    error!("unable to read logs for process with pid {pid}: {e}");
                    continue;
                }
            };
            let lines = str.lines();
            let name = match state.processes_by_pid.get(&pid) {
                Some(name) => name.clone(),
                None => {
                    warn!("unable to get process name for pid {pid}");
                    "".to_owned()
                }
            };
            for line in lines {
                state.logs.push_back(UiLogLine {
                    process: name.clone(),
                    line: line.to_owned(),
                });
            }
        }
        UiEvent::NewLogs
    }

    async fn handle_event(
        state: Arc<RwLock<LogState>>,
        jocker_action_tx: mpsc::Sender<JockerAction>,
        event_tx: broadcast::Sender<UiEvent>,
    ) {
        let mut event_rx = event_tx.subscribe();
        while let Ok(event) = event_rx.recv().await {
            let produced_event = match event {
                UiEvent::JockerEvent(JockerEvent::ProcessList(processes)) => {
                    let mut state = state.write().await;
                    Self::update_process_list(&mut state, processes);
                    None
                }
                UiEvent::SelectedProcesses(processes) => {
                    let mut state = state.write().await;
                    state.selected_processes = processes;
                    Self::refresh_log_handler(&mut state, &jocker_action_tx);
                    None
                }
                UiEvent::JockerEvent(JockerEvent::ProcessStateChange((
                    _,
                    ProcessState::Running,
                ))) => {
                    let mut state = state.write().await;
                    Self::refresh_log_handler(&mut state, &jocker_action_tx);
                    None
                }
                UiEvent::JockerEvent(JockerEvent::Logs(logs_by_pid)) => {
                    let mut state = state.write().await;
                    Some(Self::update_logs(&mut state, logs_by_pid))
                }

                _ => None,
            };
            if let Some(event) = produced_event {
                event_tx.send_or_log(event).await;
            }
        }
    }

    fn refresh_log_handler(state: &mut LogState, jocker_action_tx: &mpsc::Sender<JockerAction>) {
        if let Some(log_handle) = &state.log_handle {
            log_handle.abort();
        }
        state.logs.clear();

        let log_handle = tokio::spawn(Self::fetch_logs(
            jocker_action_tx.clone(),
            state.selected_processes.clone(),
        ));
        state.log_handle = Some(log_handle);
    }

    fn update_process_list(state: &mut LogState, processes: Vec<Process>) {
        state.processes_by_pid.clear();
        for process in processes {
            state
                .processes_by_pid
                .insert(process.pid.unwrap_or(0), process.name);
        }
    }
}

impl JockerWidgetState for LogState {
    fn is_active(&self) -> bool {
        self.active
    }
}

#[derive(Default)]
pub(super) struct LogWidget {}

impl StatefulWidget for &LogWidget {
    type State = LogState;

    fn render(self, area: Rect, buf: &mut Buffer, state: &mut Self::State) {
        trace!("render LogWidget");
        let block = Block::bordered()
            .title("[3] Logs")
            .style(state.block_border_style());

        let header = Row::new(vec!["Process", ""]);

        let rows = state.logs.iter();
        let widths = [Constraint::Max(10), Constraint::Fill(1)];
        let table = Table::new(rows, widths)
            .block(block)
            .header(header)
            .highlight_spacing(HighlightSpacing::Always)
            .row_highlight_style(state.table_row_highlight_style());
        StatefulWidget::render(table, area, buf, &mut state.table_state);
    }
}
