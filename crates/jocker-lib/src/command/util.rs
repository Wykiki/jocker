use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Child,
    sync::mpsc,
};

use crate::{
    error::Result,
    event::{JockerEvent, JockerMessage, SendOrLog},
};

#[expect(async_fn_in_trait)]
pub trait CommandLogger {
    async fn log_to_console(&mut self) -> Result<()>;
    async fn log_to_sender(&mut self, event_tx: &mpsc::Sender<JockerEvent>) -> Result<()>;
}

impl CommandLogger for Child {
    async fn log_to_console(&mut self) -> Result<()> {
        if let Some(stdout) = self.stdout.take() {
            tokio::spawn(async {
                let mut stdout_reader = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = stdout_reader.next_line().await {
                    println!("{}", line);
                }
            });
        }
        if let Some(stderr) = self.stderr.take() {
            tokio::spawn(async {
                let mut stderr_reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = stderr_reader.next_line().await {
                    println!("{}", line);
                }
            });
        }
        Ok(())
    }

    async fn log_to_sender(&mut self, event_tx: &mpsc::Sender<JockerEvent>) -> Result<()> {
        if let Some(stdout) = self.stdout.take() {
            let stdout_sender = event_tx.clone();
            tokio::spawn(async move {
                let mut stdout_reader = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = stdout_reader.next_line().await {
                    stdout_sender
                        .send_or_log(JockerEvent::Message(JockerMessage::CargoStdout(line)))
                        .await;
                }
            });
        }
        if let Some(stderr) = self.stderr.take() {
            let stderr_sender = event_tx.clone();
            tokio::spawn(async move {
                let mut stderr_reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = stderr_reader.next_line().await {
                    stderr_sender
                        .send_or_log(JockerEvent::Message(JockerMessage::CargoStderr(line)))
                        .await;
                }
            });
        }
        Ok(())
    }
}
