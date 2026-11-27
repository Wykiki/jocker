use std::sync::Arc;

use tokio::sync::mpsc;
use tokio_stream::{StreamExt as _, wrappers::ReceiverStream};
use tracing::trace;

use crate::{
    Pid,
    common::{Exec, Process, ProcessState},
    error::Result,
    event::{JockerEvent, SendOrLog},
    state::State,
};

#[derive(Debug, Default, PartialEq)]
pub struct PsArgs {
    pub processes: Vec<String>,
}

pub struct PsOutput {
    pub name: String,
    pub state: ProcessState,
    pub pid: Option<Pid>,
}

impl From<Process> for PsOutput {
    fn from(value: Process) -> Self {
        Self {
            name: value.name,
            state: value.state,
            pid: value.pid,
        }
    }
}

pub struct Ps {
    args: PsArgs,
    state: Arc<State>,
}

impl Ps {
    pub fn new(args: PsArgs, state: Arc<State>) -> Self {
        Ps { args, state }
    }

    pub async fn run(&self, event_tx: mpsc::Sender<JockerEvent>) -> Result<()> {
        trace!("Ps::run");
        let mut processes = self.state.filter_processes(&self.args.processes).await?;
        processes.sort();
        event_tx
            .send_or_log(JockerEvent::ProcessList(processes))
            .await;
        Ok(())
    }
}

impl Exec<Vec<PsOutput>> for Ps {
    async fn exec(&self) -> Result<Vec<PsOutput>> {
        let mut processes_output = vec![];
        let (tx, rx) = mpsc::channel(64);
        let mut processes_stream = ReceiverStream::new(rx);
        self.run(tx).await?;
        while let Some(JockerEvent::ProcessList(processes)) = processes_stream.next().await {
            for process in processes {
                processes_output.push(process.into());
            }
        }
        Ok(processes_output)
    }
}
