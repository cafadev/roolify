//! Docker behind a small trait, so deploy logic can be tested with a fake.
//! Every operation is idempotent: running twice ends in the same state.

use std::{collections::BTreeMap, collections::HashMap, net::Ipv4Addr, time::Duration};

use async_trait::async_trait;
use bollard::{
    auth::DockerCredentials,
    errors::Error as DockerError,
    models::{
        ContainerCreateBody, EndpointSettings, HostConfig, NetworkConnectRequest,
        NetworkCreateRequest, NetworkingConfig, PortBinding, RestartPolicy, RestartPolicyNameEnum,
    },
    query_parameters::{
        CreateContainerOptionsBuilder, CreateImageOptionsBuilder, ListContainersOptionsBuilder,
        LogsOptionsBuilder, RemoveContainerOptionsBuilder, StopContainerOptionsBuilder,
    },
    Docker,
};
use futures_util::StreamExt;
use loco_rs::{Error, Result};

use crate::registry::Login;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContainerSpec {
    pub name: String,
    pub image: String,
    pub env: Vec<(String, String)>,
    pub labels: BTreeMap<String, String>,
    pub network: String,
    /// Host ports published on all interfaces, same number inside.
    pub ports: Vec<u16>,
    /// `source:target[:ro]` mounts.
    pub binds: Vec<String>,
    pub cmd: Option<Vec<String>>,
    /// Names other containers on the network reach this one by.
    pub aliases: Vec<String>,
    /// Runs once: no restart policy (a job).
    pub one_shot: bool,
    /// Networks joined before start, with no alias.
    pub extra_networks: Vec<String>,
}

#[async_trait]
pub trait Engine: Send + Sync {
    async fn ensure_network(&self, name: &str) -> Result<()>;
    /// Pull `image`, sending `login` to its registry when there is one.
    async fn pull(
        &self,
        image: &str,
        login: Option<&Login>,
        on_line: &(dyn Fn(String) + Send + Sync),
    ) -> Result<()>;
    async fn run(&self, spec: &ContainerSpec) -> Result<()>;
    async fn ip(&self, name: &str, network: &str) -> Result<Ipv4Addr>;
    async fn remove(&self, name: &str) -> Result<()>;
    async fn containers_for_app(&self, slug: &str) -> Result<Vec<String>>;
    /// The image a container was created from, or `None` when it does not exist.
    async fn image_of(&self, name: &str) -> Result<Option<String>>;
    /// Whether the container runs; a missing container does not.
    async fn is_running(&self, name: &str) -> Result<bool>;
    /// Whether the image is on this host.
    async fn image_exists(&self, image: &str) -> Result<bool>;
    /// Stop a container, keeping it to start again.
    async fn stop(&self, name: &str) -> Result<()>;
    async fn start(&self, name: &str) -> Result<()>;
    /// `(container id, app slug)` for every running container of an app.
    async fn running_apps(&self) -> Result<Vec<(String, String)>>;
    /// Join a running container to another network under `aliases`.
    /// Already joined is not an error.
    async fn connect(&self, name: &str, network: &str, aliases: &[String]) -> Result<()>;
    /// SIGTERM, then SIGKILL after `grace`. A missing container is fine.
    async fn stop_graceful(&self, name: &str, grace: Duration) -> Result<()>;
    /// How many times Docker restarted the container.
    async fn restarts(&self, name: &str) -> Result<i64>;
    /// Run a one-shot container to its end, hand over its output lines,
    /// remove it and return its exit code. Past `timeout` it is killed,
    /// removed, and the call fails.
    async fn run_job(
        &self,
        spec: &ContainerSpec,
        timeout: Duration,
        on_line: &(dyn Fn(String) + Send + Sync),
    ) -> Result<i64>;
}

pub struct DockerEngine(Docker);

impl DockerEngine {
    /// # Errors
    /// When no Docker socket is configured.
    pub fn connect() -> Result<Self> {
        Docker::connect_with_local_defaults()
            .map(Self)
            .map_err(Error::wrap)
    }
}

fn not_found(e: &DockerError) -> bool {
    matches!(
        e,
        DockerError::DockerResponseServerError {
            status_code: 404,
            ..
        }
    )
}

fn message(e: DockerError) -> Error {
    match e {
        DockerError::DockerResponseServerError { message, .. }
        | DockerError::DockerStreamError { error: message } => Error::string(&message),
        other => Error::wrap(other),
    }
}

/// `nginx` → (`nginx`, `latest`); a reference with a tag or digest is kept whole.
fn split_tag(image: &str) -> (&str, &str) {
    let last = image.rsplit('/').next().unwrap_or(image);
    if last.contains(':') || image.contains('@') {
        (image, "")
    } else {
        (image, "latest")
    }
}

#[async_trait]
impl Engine for DockerEngine {
    async fn ensure_network(&self, name: &str) -> Result<()> {
        match self.0.inspect_network(name, None).await {
            Ok(_) => return Ok(()),
            Err(e) if not_found(&e) => {}
            Err(e) => return Err(message(e)),
        }
        let req = NetworkCreateRequest {
            name: name.to_string(),
            driver: Some("bridge".into()),
            ..Default::default()
        };
        match self.0.create_network(req).await {
            Ok(_) => Ok(()),
            // created concurrently
            Err(DockerError::DockerResponseServerError {
                status_code: 409, ..
            }) => Ok(()),
            Err(e) => Err(message(e)),
        }
    }

    async fn pull(
        &self,
        image: &str,
        login: Option<&Login>,
        on_line: &(dyn Fn(String) + Send + Sync),
    ) -> Result<()> {
        let (from, tag) = split_tag(image);
        let mut opts = CreateImageOptionsBuilder::new().from_image(from);
        if !tag.is_empty() {
            opts = opts.tag(tag);
        }
        let credentials = login.map(|l| DockerCredentials {
            username: Some(l.username.clone()),
            password: Some(l.password.clone()),
            serveraddress: Some(l.server_address()),
            ..Default::default()
        });
        let mut stream = self.0.create_image(Some(opts.build()), None, credentials);
        while let Some(item) = stream.next().await {
            let info = item.map_err(message)?;
            if let Some(detail) = info.error_detail {
                return Err(Error::string(
                    &detail.message.unwrap_or_else(|| "pull failed".into()),
                ));
            }
            if let Some(status) = info.status {
                on_line(status);
            }
        }
        Ok(())
    }

    async fn run(&self, spec: &ContainerSpec) -> Result<()> {
        match self.0.inspect_container(&spec.name, None).await {
            Ok(info) if info.state.as_ref().and_then(|s| s.running) == Some(true) => return Ok(()),
            Ok(_) => {}
            Err(e) if not_found(&e) => {
                let opts = CreateContainerOptionsBuilder::new()
                    .name(&spec.name)
                    .build();
                self.0
                    .create_container(Some(opts), create_body(spec))
                    .await
                    .map_err(message)?;
                for n in &spec.extra_networks {
                    self.connect(&spec.name, n, &[]).await?;
                }
            }
            Err(e) => return Err(message(e)),
        }
        self.0
            .start_container(&spec.name, None)
            .await
            .map_err(message)?;
        Ok(())
    }

    async fn ip(&self, name: &str, network: &str) -> Result<Ipv4Addr> {
        let info = self
            .0
            .inspect_container(name, None)
            .await
            .map_err(message)?;
        info.network_settings
            .and_then(|n| n.networks)
            .and_then(|mut n| n.remove(network))
            .and_then(|e| e.ip_address)
            .and_then(|ip| ip.parse().ok())
            .ok_or_else(|| Error::string(&format!("{name} has no address on {network}")))
    }

    async fn remove(&self, name: &str) -> Result<()> {
        let opts = RemoveContainerOptionsBuilder::new().force(true).build();
        match self.0.remove_container(name, Some(opts)).await {
            Err(e) if !not_found(&e) => Err(message(e)),
            _ => Ok(()),
        }
    }

    async fn containers_for_app(&self, slug: &str) -> Result<Vec<String>> {
        let filters = HashMap::from([("label", vec![format!("roolify.app={slug}")])]);
        let opts = ListContainersOptionsBuilder::new()
            .all(true)
            .filters(&filters)
            .build();
        let mut names: Vec<String> = self
            .0
            .list_containers(Some(opts))
            .await
            .map_err(message)?
            .into_iter()
            .filter_map(|c| c.names?.into_iter().next())
            .map(|n| n.trim_start_matches('/').to_string())
            .collect();
        names.sort();
        Ok(names)
    }

    async fn is_running(&self, name: &str) -> Result<bool> {
        match self.0.inspect_container(name, None).await {
            Ok(info) => Ok(info.state.and_then(|s| s.running) == Some(true)),
            Err(e) if not_found(&e) => Ok(false),
            Err(e) => Err(message(e)),
        }
    }

    async fn image_of(&self, name: &str) -> Result<Option<String>> {
        match self.0.inspect_container(name, None).await {
            Ok(info) => Ok(info.config.and_then(|c| c.image)),
            Err(e) if not_found(&e) => Ok(None),
            Err(e) => Err(message(e)),
        }
    }

    async fn stop(&self, name: &str) -> Result<()> {
        self.0
            .stop_container(
                name,
                None::<bollard::query_parameters::StopContainerOptions>,
            )
            .await
            .map(|_| ())
            .map_err(message)
    }

    async fn connect(&self, name: &str, network: &str, aliases: &[String]) -> Result<()> {
        let info = self
            .0
            .inspect_container(name, None)
            .await
            .map_err(message)?;
        let joined = info
            .network_settings
            .and_then(|n| n.networks)
            .is_some_and(|n| n.contains_key(network));
        if joined {
            return Ok(());
        }
        let req = NetworkConnectRequest {
            container: name.to_string(),
            endpoint_config: Some(EndpointSettings {
                aliases: (!aliases.is_empty()).then(|| aliases.to_vec()),
                ..Default::default()
            }),
        };
        self.0.connect_network(network, req).await.map_err(message)
    }

    async fn stop_graceful(&self, name: &str, grace: Duration) -> Result<()> {
        let t = i32::try_from(grace.as_secs()).unwrap_or(i32::MAX);
        let opts = StopContainerOptionsBuilder::new().t(t).build();
        match self.0.stop_container(name, Some(opts)).await {
            Err(e) if !not_found(&e) => Err(message(e)),
            _ => Ok(()),
        }
    }

    async fn restarts(&self, name: &str) -> Result<i64> {
        let info = self
            .0
            .inspect_container(name, None)
            .await
            .map_err(message)?;
        Ok(info.restart_count.unwrap_or(0))
    }

    async fn run_job(
        &self,
        spec: &ContainerSpec,
        timeout: Duration,
        on_line: &(dyn Fn(String) + Send + Sync),
    ) -> Result<i64> {
        let spec = ContainerSpec {
            one_shot: true,
            ..spec.clone()
        };
        self.remove(&spec.name).await?;
        self.run(&spec).await?;
        let waited = tokio::time::timeout(timeout, async {
            let mut wait = self.0.wait_container(&spec.name, None);
            match wait.next().await {
                Some(Ok(r)) => Ok(r.status_code),
                Some(Err(DockerError::DockerContainerWaitError { code, .. })) => Ok(code),
                Some(Err(e)) => Err(message(e)),
                None => Err(Error::string("the job's wait ended without a status")),
            }
        })
        .await;
        let opts = LogsOptionsBuilder::new().stdout(true).stderr(true).build();
        let mut logs = self.0.logs(&spec.name, Some(opts));
        while let Some(Ok(chunk)) = logs.next().await {
            for line in chunk.to_string().lines() {
                on_line(line.to_string());
            }
        }
        self.remove(&spec.name).await?;
        match waited {
            Ok(code) => code,
            Err(_) => Err(Error::string(&format!(
                "job timed out after {}s",
                timeout.as_secs()
            ))),
        }
    }

    async fn start(&self, name: &str) -> Result<()> {
        self.0
            .start_container(
                name,
                None::<bollard::query_parameters::StartContainerOptions>,
            )
            .await
            .map(|_| ())
            .map_err(message)
    }

    async fn running_apps(&self) -> Result<Vec<(String, String)>> {
        let filters = HashMap::from([("label", vec!["roolify.app".to_string()])]);
        let opts = ListContainersOptionsBuilder::new()
            .filters(&filters)
            .build();
        Ok(self
            .0
            .list_containers(Some(opts))
            .await
            .map_err(message)?
            .into_iter()
            .filter_map(|c| Some((c.id?, c.labels?.remove("roolify.app")?)))
            .collect())
    }

    async fn image_exists(&self, image: &str) -> Result<bool> {
        match self
            .0
            .inspect_image(
                image,
                None::<bollard::query_parameters::InspectImageOptions>,
            )
            .await
        {
            Ok(_) => Ok(true),
            Err(e) if not_found(&e) => Ok(false),
            Err(e) => Err(message(e)),
        }
    }
}

fn create_body(spec: &ContainerSpec) -> ContainerCreateBody {
    // `hostname` = container name, so an app (and a log line) can tell
    // which deployment answered.
    let port_bindings = spec
        .ports
        .iter()
        .map(|p| {
            let binding = PortBinding {
                host_ip: None,
                host_port: Some(p.to_string()),
            };
            (format!("{p}/tcp"), Some(vec![binding]))
        })
        .collect::<HashMap<_, _>>();
    ContainerCreateBody {
        hostname: Some(spec.name.clone()),
        image: Some(spec.image.clone()),
        env: Some(spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect()),
        labels: Some(spec.labels.clone().into_iter().collect()),
        cmd: spec.cmd.clone(),
        exposed_ports: (!spec.ports.is_empty())
            .then(|| spec.ports.iter().map(|p| format!("{p}/tcp")).collect()),
        host_config: Some(HostConfig {
            restart_policy: Some(RestartPolicy {
                name: Some(if spec.one_shot {
                    RestartPolicyNameEnum::NO
                } else {
                    RestartPolicyNameEnum::UNLESS_STOPPED
                }),
                maximum_retry_count: None,
            }),
            network_mode: Some(spec.network.clone()),
            binds: (!spec.binds.is_empty()).then(|| spec.binds.clone()),
            port_bindings: (!port_bindings.is_empty()).then_some(port_bindings),
            ..Default::default()
        }),
        networking_config: Some(NetworkingConfig {
            endpoints_config: Some(HashMap::from([(
                spec.network.clone(),
                EndpointSettings {
                    aliases: (!spec.aliases.is_empty()).then(|| spec.aliases.clone()),
                    ..Default::default()
                },
            )])),
        }),
        ..Default::default()
    }
}
