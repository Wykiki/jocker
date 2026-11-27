use std::collections::BTreeMap;

use tracing::error;

use crate::{
    common::{Process, ProcessState, Stack},
    logs::LogsArgs,
    types::ProcessName,
};

#[derive(Debug, Clone)]
pub enum JockerAction {
    Log(LogsArgs),
    Restart(Vec<ProcessName>),
    Start(Vec<ProcessName>),
    Stop(Vec<ProcessName>),
    // Process
    ProcessFilter(Vec<ProcessName>),
    // Stack
    StackList,
    StackSetCurrent(String),
}

#[derive(Debug, Clone)]
pub enum JockerEvent {
    /// Process listing
    ProcessList(Vec<Process>),
    /// State update on a child process
    ProcessStateChange((ProcessName, ProcessState)),
    /// Logs emitted by processes
    Logs(BTreeMap<usize, Vec<u8>>),
    /// Stack update
    StackChange(Stack),
    /// Stack listing
    StackList(Vec<Stack>),
    /// Jocker main process aborted with a reason
    Abort(String),
    /// Generic message for UI feedback
    Message(JockerMessage),
}

#[derive(Debug, Clone)]
pub enum JockerMessage {
    CargoStdout(String),
    CargoStderr(String),
    ProcessAlreadyStarted(String),
    ProcessAlreadyStopped(String),
    ProcessStartError(ProcessName, String),
    ProcessStopping(String),
}

pub trait SendOrLog<T> {
    fn send_or_log(&self, event: T) -> impl std::future::Future<Output = ()>;
}

impl<T> SendOrLog<T> for tokio::sync::broadcast::Sender<T> {
    async fn send_or_log(&self, event: T) {
        if let Err(e) = self.send(event) {
            error!("unable to send value {e}");
        }
    }
}

impl<T> SendOrLog<T> for tokio::sync::mpsc::Sender<T> {
    async fn send_or_log(&self, event: T) {
        if let Err(e) = self.send(event).await {
            error!("unable to send value {e}");
        }
    }
}
