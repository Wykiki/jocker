use std::{path::PathBuf, sync::Arc};

use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{error, trace};

use crate::error::Result;
use crate::event::{JockerAction, JockerEvent, SendOrLog};
use crate::logs::{Logs, LogsArgs};
use crate::ps::{Ps, PsArgs};
use crate::start::{Start, StartArgs};
use crate::state::State;
use crate::stop::{Stop, StopArgs};
use crate::types::ProcessName;

pub struct JockerChannel {
    action_tx: mpsc::Sender<JockerAction>,
    event_rx: mpsc::Receiver<JockerEvent>,
}

impl JockerChannel {
    pub fn action_tx(&self) -> &mpsc::Sender<JockerAction> {
        &self.action_tx
    }

    pub fn event_rx(&self) -> &mpsc::Receiver<JockerEvent> {
        &self.event_rx
    }

    pub fn into_inner(self) -> (mpsc::Sender<JockerAction>, mpsc::Receiver<JockerEvent>) {
        (self.action_tx, self.event_rx)
    }
}

pub struct Jocker {
    state: Arc<State>,
}

impl Jocker {
    /// Intialize Jocker state.
    /// Spawns a tokio task for action processing.
    pub async fn new(
        refresh: bool,
        stack: Option<String>,
        target_dir: Option<impl Into<PathBuf>>,
    ) -> Result<(Self, JockerChannel)> {
        let state = Arc::new(State::new(refresh, stack, target_dir).await?);
        let (action_tx, action_rx) = mpsc::channel(64);
        let (event_tx, event_rx) = mpsc::channel(64);
        tokio::spawn(receive(state.clone(), action_rx, event_tx));
        Ok((
            Self { state },
            JockerChannel {
                action_tx,
                event_rx,
            },
        ))
    }

    #[deprecated = "should be removed in favor of message interactions"]
    pub fn state(&self) -> Arc<State> {
        self.state.clone()
    }
}

async fn receive(
    state: Arc<State>,
    mut action_rx: mpsc::Receiver<JockerAction>,
    event_tx: mpsc::Sender<JockerEvent>,
) {
    let mut action_handle: Option<JoinHandle<Result<()>>> = None;
    let mut log_handle: Option<JoinHandle<Result<()>>> = None;
    while let Some(event) = action_rx.recv().await {
        trace!("receive action: {event:?}");
        if let Some(handle) = action_handle
            && let Err(e) = handle.await
        {
            error!("action_handle error: {e}");
        }
        action_handle = None;

        match event {
            JockerAction::Log(args) => {
                if let Some(handle) = log_handle {
                    handle.abort();
                }
                log_handle = Some(log(state.clone(), event_tx.clone(), args).await);
            }
            JockerAction::Restart(processes) => {
                action_handle = Some(restart(state.clone(), event_tx.clone(), processes).await);
            }
            JockerAction::Start(processes) => {
                action_handle = Some(start(state.clone(), event_tx.clone(), processes).await);
            }
            JockerAction::Stop(processes) => {
                action_handle = Some(stop(state.clone(), event_tx.clone(), processes).await);
            }
            JockerAction::ProcessFilter(processes) => {
                action_handle = Some(ps(state.clone(), event_tx.clone(), processes).await);
            }
            JockerAction::StackList => {
                action_handle = Some(stack_list(state.clone(), event_tx.clone()).await);
            }
            JockerAction::StackSetCurrent(stack) => {
                action_handle = Some(stack_set(state.clone(), event_tx.clone(), stack).await);
            }
        }
    }
    event_tx
        .send_or_log(JockerEvent::Abort(
            "broken jocker action receive loop".to_owned(),
        ))
        .await
}

pub async fn log(
    state: Arc<State>,
    event_tx: mpsc::Sender<JockerEvent>,
    args: LogsArgs,
) -> JoinHandle<Result<()>> {
    trace!("Jocker::log");
    tokio::spawn(async move { Logs::new(args, state).run(event_tx.clone()).await })
}

pub async fn ps(
    state: Arc<State>,
    event_tx: mpsc::Sender<JockerEvent>,
    processes: Vec<ProcessName>,
) -> JoinHandle<Result<()>> {
    trace!("Jocker::ps");
    tokio::spawn(async move {
        Ps::new(PsArgs { processes }, state)
            .run(event_tx.clone())
            .await
    })
}

pub async fn restart(
    state: Arc<State>,
    event_tx: mpsc::Sender<JockerEvent>,
    processes: Vec<ProcessName>,
) -> JoinHandle<Result<()>> {
    trace!("Jocker::restart");
    tokio::spawn(async move {
        Stop::new(
            StopArgs {
                processes: processes.clone(),
                kill: false,
            },
            state.clone(),
        )
        .run(event_tx.clone())
        .await?;
        Start::new(StartArgs { processes }, state.clone())
            .run(event_tx.clone())
            .await
    })
}

pub async fn stack_list(
    state: Arc<State>,
    event_tx: mpsc::Sender<JockerEvent>,
) -> JoinHandle<Result<()>> {
    trace!("Jocker::stack_list");
    tokio::spawn(async move {
        event_tx
            .send_or_log(JockerEvent::StackList(state.get_stacks().await?))
            .await;
        Ok(())
    })
}

pub async fn stack_set(
    state: Arc<State>,
    event_tx: mpsc::Sender<JockerEvent>,
    stack: String,
) -> JoinHandle<Result<()>> {
    trace!("Jocker::stack_set");
    tokio::spawn(async move {
        state.set_current_stack(&Some(stack.clone())).await?;
        event_tx
            .send_or_log(JockerEvent::StackChange(state.get_stack(&stack).await?))
            .await;
        Ps::new(PsArgs { processes: vec![] }, state)
            .run(event_tx.clone())
            .await
    })
}

pub async fn start(
    state: Arc<State>,
    event_tx: mpsc::Sender<JockerEvent>,
    processes: Vec<ProcessName>,
) -> JoinHandle<Result<()>> {
    trace!("Jocker::start");
    tokio::spawn(async move {
        Start::new(StartArgs { processes }, state)
            .run(event_tx.clone())
            .await
    })
}

pub async fn stop(
    state: Arc<State>,
    event_tx: mpsc::Sender<JockerEvent>,
    processes: Vec<ProcessName>,
) -> JoinHandle<Result<()>> {
    trace!("Jocker::stop");
    tokio::spawn(async move {
        Stop::new(
            StopArgs {
                processes,
                kill: false,
            },
            state.clone(),
        )
        .run(event_tx.clone())
        .await
    })
}
