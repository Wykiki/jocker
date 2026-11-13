use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    process::Stdio,
    time::Duration,
};

use pueue_lib::{
    Client, Group, Request, Response, Settings, Task, TaskStatus,
    message::{
        AddRequest, GroupRequest, KillRequest, LogRequest, ResetRequest, ResetTarget, Signal,
        StreamRequest, TaskSelection,
    },
    network::socket::ConnectionSettings,
    secret::read_shared_secret,
};
use snap::read::FrameDecoder;
use tokio::{
    process::{Child, Command},
    sync::{Mutex, mpsc::Sender},
    time::sleep,
};
use tracing::warn;

use crate::error::{Error, InnerError, Result};

pub(crate) struct Pueue {
    group: String,
    client: Mutex<Client>,
}

impl Pueue {
    pub(crate) async fn new(project_id: &str) -> Result<Self> {
        // Try to start pueued if initial client creation fails
        let mut client = match Self::client().await {
            Ok(client) => client,
            Err(_) => {
                Pueued::daemonize().await?;
                Self::wait_for_daemon(Duration::from_secs(10), 0).await?;
                Self::client().await?
            }
        };
        let group = Self::init_or_get_group(&mut client, project_id).await?;
        Ok(Self {
            group,
            client: Mutex::new(client),
        })
    }

    pub fn group(&self) -> &str {
        &self.group
    }

    pub(crate) async fn client() -> Result<Client> {
        let (settings, _) = Settings::read(&None)?;
        let connection_settings = ConnectionSettings::try_from(settings.shared.clone())?;
        let secret = read_shared_secret(&settings.shared.shared_secret_path())?;
        let client = Client::new(connection_settings, &secret, true)
            .await
            .map_err(|e| InnerError::Pueue(Box::new(pueue_lib::Error::Generic(e.to_string()))))?;
        Ok(client)
    }

    pub(crate) async fn start(
        &self,
        process_name: String,
        command: String,
        path: PathBuf,
        envs: HashMap<String, String>,
    ) -> Result<usize> {
        if let Some(process) = self.processes().await?.get(&process_name) {
            self.remove(process.0).await?;
        }
        let mut client = self.client.lock().await;
        client
            .send_request(Request::Add(AddRequest {
                command,
                path,
                envs,
                group: self.group.clone(),
                label: Some(process_name.clone()),
                ..Default::default()
            }))
            .await?;
        let rsp = client.receive_response().await?;
        let task_id = match rsp {
            Response::AddedTask(task) => task.task_id,
            e => {
                return Err(Error::new(
                    pueue_lib::Error::Generic(format!("{:?}", e)).into(),
                ));
            }
        };
        drop(client);
        while !matches!(
            self.process_status(&task_id).await?,
            Some(TaskStatus::Running { .. })
        ) {
            sleep(Duration::from_millis(100)).await;
        }
        Ok(task_id)
    }

    pub(crate) async fn processes(&self) -> Result<HashMap<String, (usize, TaskStatus)>> {
        Ok(self
            .processes_by_pid()
            .await?
            .into_iter()
            .map(|entry| {
                (
                    entry.1.label.clone().unwrap_or("NONE".to_string()),
                    (entry.1.id, entry.1.status.clone()),
                )
            })
            .collect())
    }

    async fn processes_by_pid(&self) -> Result<HashMap<usize, Task>> {
        let mut client = self.client.lock().await;
        client.send_request(Request::Status).await?;
        let rsp = client.receive_response().await?;
        match rsp {
            Response::Status(state) => {
                let task_ids = state.task_ids_in_group(&self.group);
                let tasks = state
                    .tasks
                    .into_iter()
                    .filter(|entry| task_ids.contains(&entry.0))
                    .map(|entry| (entry.1.id, entry.1))
                    .collect();
                Ok(tasks)
            }
            e => Err(Error::new(
                pueue_lib::Error::Generic(format!("{:?}", e)).into(),
            )),
        }
    }

    async fn process_status(&self, pid: &usize) -> Result<Option<TaskStatus>> {
        Ok(self
            .processes_by_pid()
            .await?
            .get(pid)
            .map(|p| p.status.clone()))
    }

    pub(crate) async fn logs(
        &self,
        log_tx: Sender<BTreeMap<usize, Vec<u8>>>,
        pid: usize,
        lines: Option<usize>,
        follow: bool,
    ) -> Result<()> {
        match follow {
            true => self.follow(log_tx, pid, lines).await,
            false => self.log(log_tx, pid, lines).await,
        }
    }

    async fn log(
        &self,
        log_tx: Sender<BTreeMap<usize, Vec<u8>>>,
        pid: usize,
        lines: Option<usize>,
    ) -> Result<()> {
        let mut client = self.client.lock().await;

        client
            .send_request(LogRequest {
                tasks: TaskSelection::TaskIds(vec![pid]),
                lines,
                send_logs: true,
            })
            .await?;
        let response = client.receive_response().await?;
        match response {
            Response::Log(response) => {
                let msg = response
                    .into_iter()
                    .map(|(pid, response)| {
                        let compressed_bytes = response.output.clone().unwrap_or_default();
                        let mut decompressor = FrameDecoder::new(compressed_bytes.as_slice());
                        let mut buf = vec![];
                        std::io::copy(&mut decompressor, &mut buf).unwrap();
                        (pid, buf)
                    })
                    .collect();
                if let Err(e) = log_tx.send(msg).await {
                    warn!("unable to forward pueue log response: {e}");
                }
            }
            other => {
                return Err(Error::new(
                    pueue_lib::Error::Generic(format!(
                        "Received unhandled Response message during logs streaming: {other:?}"
                    ))
                    .into(),
                ));
            }
        }
        Ok(())
    }

    async fn follow(
        &self,
        log_tx: Sender<BTreeMap<usize, Vec<u8>>>,
        pid: usize,
        lines: Option<usize>,
    ) -> Result<()> {
        // Create its own client to avoid blocking
        let mut client = Self::client().await?;
        client
            .send_request(StreamRequest {
                tasks: TaskSelection::TaskIds(vec![pid]),
                lines,
            })
            .await?;

        loop {
            let response = client.receive_response().await?;
            match response {
                Response::Stream(response) => {
                    let entries = response
                        .logs
                        .into_iter()
                        .map(|(pid, text)| (pid, text.into_bytes()))
                        .collect();
                    if let Err(e) = log_tx.send(entries).await {
                        warn!("unable to forward pueue stream response for pid {pid}: {e}");
                    }
                }
                Response::Close => break,
                Response::Failure(text) => {
                    return Err(Error::new(
                        pueue_lib::Error::Generic(format!("Failure during logs streaming: {text}"))
                            .into(),
                    ));
                }
                other => {
                    return Err(Error::new(
                        pueue_lib::Error::Generic(format!(
                            "Received unhandled Response message during logs streaming: {other:?}"
                        ))
                        .into(),
                    ));
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn stop(&self, pid: usize, kill: bool) -> Result<()> {
        let signal = Some(if kill {
            Signal::SigKill
        } else {
            Signal::SigTerm
        });
        let mut client = self.client.lock().await;
        client
            .send_request(Request::Kill(KillRequest {
                tasks: TaskSelection::TaskIds(vec![pid]),
                signal,
            }))
            .await?;
        let rsp = client.receive_response().await?;
        if !rsp.success() {
            return Err(Error::new(
                pueue_lib::Error::Generic(format!("{:?}", rsp)).into(),
            ));
        }
        drop(client);
        while !matches!(
            self.process_status(&pid).await?,
            Some(TaskStatus::Done { .. })
        ) {
            sleep(Duration::from_millis(100)).await;
        }
        Ok(())
    }

    async fn remove(&self, pid: usize) -> Result<()> {
        let mut client = self.client.lock().await;
        client.send_request(Request::Remove(vec![pid])).await?;
        let rsp = client.receive_response().await?;
        if !rsp.success() {
            return Err(Error::new(
                pueue_lib::Error::Generic(format!("{:?}", rsp)).into(),
            ));
        }
        drop(client);
        while self.process_status(&pid).await?.is_some() {
            sleep(Duration::from_millis(100)).await;
        }
        Ok(())
    }

    pub(crate) async fn clean(self) -> Result<()> {
        self.reset_group(&self.group).await?;
        self.remove_group(&self.group).await
    }

    async fn init_or_get_group(client: &mut Client, project_id: &str) -> Result<String> {
        let group = format!("jocker-{project_id}");
        if !groups(client).await?.contains_key(&group) {
            add_group(client, &group).await?;
        }
        Ok(group)
    }

    async fn reset_group(&self, group: &str) -> Result<()> {
        let mut client = self.client.lock().await;
        client
            .send_request(ResetRequest {
                target: ResetTarget::Groups(vec![group.to_owned()]),
            })
            .await?;
        let response = client.receive_response().await?;
        if !response.success() {
            return Err(Error::new(
                pueue_lib::Error::Generic(format!("{:?}", response)).into(),
            ));
        }
        drop(client);
        while !self.processes().await?.is_empty() {
            sleep(Duration::from_millis(100)).await;
            // TODO: Handle timeout
        }
        Ok(())
    }

    async fn remove_group(&self, group: &str) -> Result<()> {
        let mut client = self.client.lock().await;
        client
            .send_request(GroupRequest::Remove(group.to_owned()))
            .await?;
        let response = client.receive_response().await?;
        if !response.success() {
            return Err(Error::new(
                pueue_lib::Error::Generic(format!("{:?}", response)).into(),
            ));
        }
        Ok(())
    }

    async fn wait_for_daemon(timeout: Duration, count: u32) -> Result<()> {
        let duration = Duration::from_millis(100) * (2 ^ count);
        if duration > timeout {
            Self::client().await?;
        }
        let rsp = Self::client().await;
        if rsp.is_err() {
            if duration.as_secs() > 1 {
                println!(
                    "pueue daemon unreachable, waiting for {} seconds",
                    duration.as_secs(),
                );
            }
            sleep(duration).await;
            Box::pin(Self::wait_for_daemon(timeout, count + 1)).await?;
        }
        Ok(())
    }
}

pub(crate) struct Pueued;

impl Pueued {
    /// Launch `pueued` as a background daemon
    pub async fn daemonize() -> Result<Child> {
        let mut build = Command::new("pueued");
        build.stdout(Stdio::piped()).stderr(Stdio::piped());
        build.arg("-d");
        let build = build.spawn().map_err(Error::with_context(
            pueue_lib::Error::Generic("Unable to start `pueued -d` command".to_string()).into(),
        ))?;
        Ok(build)
    }
}

// Groups

async fn groups(client: &mut Client) -> Result<BTreeMap<String, Group>> {
    client
        .send_request(Request::Group(GroupRequest::List))
        .await?;
    match client.receive_response().await? {
        Response::Group(rsp) => Ok(rsp.groups),
        _ => unreachable!(),
    }
}

async fn add_group(client: &mut Client, group: &str) -> Result<()> {
    client
        .send_request(Request::Group(GroupRequest::Add {
            name: group.to_string(),
            parallel_tasks: Some(0), // Unlimited
        }))
        .await?;
    let response = client.receive_response().await?;
    if !response.success() {
        return Err(Error::new(
            pueue_lib::Error::Generic(format!("{:?}", response)).into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;

    #[tokio::test]
    async fn group_init() {
        let project_id = format!("pueue-test-{}", Utc::now().timestamp_millis());

        let p = Pueue::new(&project_id).await.unwrap(); // Group does not exist, create it
        let group_name = p.group;
        let mut client = Pueue::client().await.unwrap();
        let grps = groups(&mut client).await.unwrap();
        assert!(grps.contains_key(&group_name));
        drop(client);

        let p = Pueue::new(&project_id).await.unwrap(); // Group already exists
        let group_name = p.group.clone();
        let mut client = Pueue::client().await.unwrap();
        let grps = groups(&mut client).await.unwrap();
        assert!(grps.contains_key(&group_name));
        drop(client);

        p.clean().await.unwrap();
        let mut client = Pueue::client().await.unwrap();
        let grps = groups(&mut client).await.unwrap();
        assert!(!grps.contains_key(&group_name));
        drop(client);
    }
}
