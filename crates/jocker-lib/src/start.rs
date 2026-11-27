use std::{collections::HashMap, sync::Arc};

use dotenvy::dotenv_iter;
use once_cell::sync::OnceCell;
use regex::Regex;
use tokio::sync::mpsc;
use tracing::debug;

use crate::{
    Pid,
    command::{cargo::Cargo, util::CommandLogger},
    common::{Exec, Process, ProcessState},
    error::{Error, InnerError, Result},
    event::{JockerEvent, JockerMessage, SendOrLog},
    state::State,
};

#[derive(Debug, Default, PartialEq)]
pub struct StartArgs {
    pub processes: Vec<String>,
}

pub struct Start {
    args: StartArgs,
    state: Arc<State>,
}

impl Start {
    pub fn new(args: StartArgs, state: Arc<State>) -> Self {
        Start { args, state }
    }

    async fn build(
        &self,
        processes: &[Process],
        event_tx: &mpsc::Sender<JockerEvent>,
    ) -> Result<()> {
        let binaries: Vec<&str> = processes.iter().map(|p| p.binary()).collect();
        let cargo_args: Vec<&str> = processes
            .iter()
            .flat_map(|p| p.cargo_args())
            .map(String::as_str)
            .collect();
        match Cargo::build(
            self.state.get_target_dir(),
            binaries.as_slice(),
            cargo_args.as_slice(),
        )
        .await
        {
            Ok(mut build_process) => {
                build_process.log_to_sender(event_tx).await?;
                let build_exit_status = build_process.wait().await?;

                if !build_exit_status.success() {
                    return Err(Error::new(InnerError::Start(format!(
                        "Build produced exit code {}",
                        build_exit_status
                    ))));
                }
            }
            Err(e) => {
                println!("Error while building crates: {e}");
                for process in processes {
                    self.state
                        .set_state(process.name(), ProcessState::Stopped)
                        .await?;
                }
            }
        }
        Ok(())
    }

    pub async fn run(&self, event_tx: mpsc::Sender<JockerEvent>) -> Result<()> {
        let processes = self.state.filter_processes(&self.args.processes).await?;
        for process in &processes {
            self.state
                .set_state(process.name(), ProcessState::Building)
                .await?;
            event_tx
                .send_or_log(JockerEvent::ProcessStateChange((
                    process.name().to_owned(),
                    ProcessState::Building,
                )))
                .await;
        }
        self.build(processes.as_slice(), &event_tx).await?;
        for process in processes {
            let process_name = process.name().to_string();
            event_tx
                .send_or_log(JockerEvent::ProcessStateChange((
                    process_name.clone(),
                    ProcessState::Starting,
                )))
                .await;
            match self.run_process(process, event_tx.clone()).await {
                Ok(pid) => {
                    self.state
                        .set_state(&process_name, ProcessState::Running)
                        .await?;
                    self.state.set_pid(&process_name, Some(pid)).await?;
                    event_tx
                        .send_or_log(JockerEvent::ProcessStateChange((
                            process_name.clone(),
                            ProcessState::Running,
                        )))
                        .await;
                }
                Err(e) => {
                    self.state
                        .set_state(&process_name, ProcessState::Stopped)
                        .await?;
                    self.state.set_pid(&process_name, None).await?;
                    event_tx
                        .send_or_log(JockerEvent::ProcessStateChange((
                            process_name.clone(),
                            ProcessState::Stopped,
                        )))
                        .await;
                    event_tx
                        .send_or_log(JockerEvent::Message(JockerMessage::ProcessStartError(
                            process_name.clone(),
                            e.to_string(),
                        )))
                        .await;
                }
            };
        }
        Ok(())
    }

    async fn run_process(
        &self,
        process: Process,
        event_tx: mpsc::Sender<JockerEvent>,
    ) -> Result<Pid> {
        let process_name = process.name().to_string();
        if let Some(pid) = process.pid
            && process.state != ProcessState::Stopped
            && process.state != ProcessState::Building
        {
            event_tx
                .send_or_log(JockerEvent::Message(JockerMessage::ProcessAlreadyStarted(
                    process_name,
                )))
                .await;
            return Ok(pid);
        }
        let mut env: HashMap<String, String> = HashMap::new();
        if let Ok(dotenv) = dotenv_iter() {
            for (key, val) in dotenv.flatten() {
                debug!("process {}, .env variable {} = {}", process_name, key, val);
                env.insert(key, val);
            }
        }
        for (key, val) in process.env.iter() {
            env.insert(key.to_string(), val.to_string());
        }
        let env = env;

        let mut command = vec![];
        command.push(format!("./target/debug/{}", process.binary()));
        for arg in process.args() {
            command.push(envsubst(arg, &env));
        }

        let pid = self
            .state
            .scheduler()
            .start(
                process_name.clone(),
                command.join(" "),
                self.state.get_target_dir().to_path_buf(),
                env,
            )
            .await?;
        Ok(pid)
    }
}

impl Exec<()> for Start {
    async fn exec(&self) -> Result<()> {
        let (tx, mut rx) = mpsc::channel(64);
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                if let JockerEvent::Message(message) = event {
                    match message {
                        JockerMessage::CargoStdout(line) | JockerMessage::CargoStderr(line) => {
                            println!("{line}")
                        }
                        JockerMessage::ProcessAlreadyStarted(process) => {
                            println!("Process already started : {process}")
                        }
                        JockerMessage::ProcessAlreadyStopped(process) => {
                            println!("Process already stopped : {process}")
                        }
                        JockerMessage::ProcessStopping(process) => {
                            println!("Stopping process : {process}")
                        }
                        JockerMessage::ProcessStartError(process, e) => {
                            println!("{process} in error: {e}")
                        }
                    }
                }
            }
        });
        self.run(tx).await
    }
}

static ENVSUBST_REGEX: OnceCell<Regex> = OnceCell::new();

pub fn envsubst(value: &str, env: &HashMap<String, String>) -> String {
    let re = ENVSUBST_REGEX.get_or_init(|| Regex::new(r"\$\{([a-zA-Z0-9-_:/.\[\]]*)}").unwrap());

    let mut last_range_end = 0;
    let mut ret = "".to_string();
    // We take all captures, replace them by their associated env value, then build a new string
    // keeping the characters outside of placeholders, using captures' ranges.
    for capture in re.captures_iter(value) {
        let (_, [name]) = capture.extract();
        let range = capture
            .get(0)
            .expect("Cannot happen as i == 0 is guaranteed to return Some")
            .range();
        if range.start != 0 {
            ret.push_str(&value[last_range_end..range.start]);
        }
        last_range_end = range.end;
        let split: Vec<&str> = name.split(":-").collect();
        let var_name = split.first().map(|s| s.to_string()).unwrap_or_default();
        let default = split.get(1).map(|s| s.to_string());
        let var_value = env
            .get(&var_name)
            .map(|s| s.to_string())
            .or(default)
            .unwrap_or_default();
        ret.push_str(&var_value);
    }
    if last_range_end != value.len() {
        ret.push_str(&value[last_range_end..value.len()]);
    }
    ret
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use crate::start::envsubst;

    #[test]
    fn test_envsubst() {
        let mut env = HashMap::new();
        assert_eq!(&envsubst("${FOO:-baz}", &env), "baz");
        env.insert("FOO".to_string(), "BAR".to_string());
        assert_eq!(&envsubst("FOO", &env), "FOO");
        assert_eq!(&envsubst("${FOO}", &env), "BAR");
        assert_eq!(&envsubst("${FOO:-baz}", &env), "BAR");
    }
}
