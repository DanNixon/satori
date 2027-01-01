use crate::{DummyStreamParams, wait_for_url};
use s3::{Bucket, BucketConfiguration, Region, creds::Credentials};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    task::JoinHandle,
    time::sleep,
};
use tracing::debug;

pub const KUBE_CONTEXT: &str = "kind-satori-integration-tests";

pub const EVENT_PROCESSOR_URL: &str = "http://localhost:8000";
pub const ARCHIVER_URL: &str = "http://localhost:8001";
pub const GARAGE_ENDPOINT: &str = "http://localhost:3900";

pub const ARCHIVER_SERVICE_URL: &str = "http://satori-archiver:8000";
pub const EVENT_PROCESSOR_STATE_DIR: &str = "/state";
pub const ARCHIVER_STORAGE_DIR: &str = "/data";

pub const GARAGE_ACCESS_KEY: &str = "garageadmin";
pub const GARAGE_SECRET_KEY: &str = "garageadminsecret";
pub const GARAGE_REGION: &str = "garage";
pub const GARAGE_BUCKET: &str = "satori";

const STARTUP_TIMEOUT: Duration = Duration::from_secs(600);

/// URL of a dummy HLS stream deployed into the cluster by the Tiltfile.
pub fn dummy_stream_url(name: &str) -> String {
    format!("http://dummy-hls-{name}:8000/stream.m3u8")
}

/// Builder for a [`TestEnvironment`].
#[derive(Default)]
pub struct TestEnvironmentBuilder {
    archiver_config: Option<String>,
    event_processor_config: Option<String>,
    streams: Vec<(String, DummyStreamParams)>,
    use_s3: bool,
}

impl TestEnvironmentBuilder {
    pub fn archiver_config(mut self, config: impl Into<String>) -> Self {
        self.archiver_config = Some(config.into());
        self
    }

    pub fn event_processor_config(mut self, config: impl Into<String>) -> Self {
        self.event_processor_config = Some(config.into());
        self
    }

    /// Add a dummy HLS stream named `name` (this is also the camera name in
    /// the event processor configuration, see [`dummy_stream_url`]).
    pub fn stream(mut self, name: &str, params: DummyStreamParams) -> Self {
        self.streams.push((name.to_string(), params));
        self
    }

    /// Deploy Garage and create a bucket for the archiver to store objects in.
    pub fn with_s3(mut self) -> Self {
        self.use_s3 = true;
        self
    }

    pub async fn start(self) -> TestEnvironment {
        let archiver_config = self
            .archiver_config
            .expect("archiver configuration must be set");
        let event_processor_config = self
            .event_processor_config
            .expect("event processor configuration must be set");

        let root = workspace_root();
        let run_dir = tempfile::tempdir().expect("test directory should be created");

        std::fs::write(run_dir.path().join("storage.toml"), archiver_config)
            .expect("archiver configuration should be written");
        std::fs::write(
            run_dir.path().join("event-processor.toml"),
            event_processor_config,
        )
        .expect("event processor configuration should be written");

        if self.use_s3 {
            std::fs::write(run_dir.path().join("garage.toml"), garage_config())
                .expect("Garage configuration should be written");
        }

        let streams_dir = run_dir.path().join("streams");
        std::fs::create_dir_all(&streams_dir).expect("streams directory should be created");
        for (name, params) in &self.streams {
            std::fs::write(
                streams_dir.join(format!("{name}.sh")),
                stream_script(params),
            )
            .expect("stream script should be written");
        }

        ensure_cluster(&root).await;

        let namespace = format!("satori-it-{:08x}", rand::random::<u32>());

        let mut cmd = Command::new("kubectl");
        cmd.args(["--context", KUBE_CONTEXT, "create", "namespace", &namespace]);
        run_command(cmd).await;

        let tilt = TiltProcess::start(&root, &run_dir, &namespace, self.use_s3).await;

        wait_for_url(EVENT_PROCESSOR_URL, STARTUP_TIMEOUT)
            .await
            .expect("event processor should be running");
        wait_for_url(ARCHIVER_URL, STARTUP_TIMEOUT)
            .await
            .expect("archiver should be running");

        for (name, _) in &self.streams {
            wait_for_deployment(&namespace, &format!("dummy-hls-{name}"), STARTUP_TIMEOUT).await;
        }

        // Port-forwards bypass the Kubernetes Service load balancing, make sure
        // the in-cluster service connections used by the components work
        // before the test starts triggering events.
        wait_for_service_connectivity(
            &namespace,
            "satori-event-processor",
            "satori-archiver",
            8000,
            STARTUP_TIMEOUT,
        )
        .await;

        for (name, _) in &self.streams {
            let stream_host = format!("dummy-hls-{name}");
            for source in ["satori-event-processor", "satori-archiver"] {
                wait_for_service_connectivity(
                    &namespace,
                    source,
                    &stream_host,
                    8000,
                    STARTUP_TIMEOUT,
                )
                .await;
            }
        }

        let bucket = if self.use_s3 {
            wait_for_url(GARAGE_ENDPOINT, STARTUP_TIMEOUT)
                .await
                .expect("Garage should be running");
            wait_for_service_connectivity(
                &namespace,
                "satori-archiver",
                "garage",
                3900,
                STARTUP_TIMEOUT,
            )
            .await;
            Some(create_bucket(GARAGE_ENDPOINT, STARTUP_TIMEOUT).await)
        } else {
            None
        };

        TestEnvironment {
            namespace,
            tilt: Some(tilt),
            bucket,
            _run_dir: run_dir,
            stopped: false,
        }
    }
}

/// An isolated Satori deployment running in the integration test cluster.
pub struct TestEnvironment {
    namespace: String,
    tilt: Option<TiltProcess>,
    bucket: Option<Box<Bucket>>,
    _run_dir: TempDir,
    stopped: bool,
}

impl TestEnvironment {
    pub fn builder() -> TestEnvironmentBuilder {
        TestEnvironmentBuilder::default()
    }

    /// The S3 bucket backing the archiver (only available when built with
    /// [`TestEnvironmentBuilder::with_s3`]).
    pub fn s3_bucket(&self) -> &Bucket {
        self.bucket
            .as_deref()
            .expect("environment was not created with S3 storage")
    }

    /// Read the event processor's state file.
    pub async fn event_processor_state(&self) -> String {
        self.kubectl_exec(
            "deployment/satori-event-processor",
            &["/bin/cat", "/state/active_events.json"],
        )
        .await
    }

    /// List a directory in the archiver's local storage volume.
    pub async fn archiver_list_dir(&self, relative_path: &str) -> Vec<String> {
        let path = format!("{ARCHIVER_STORAGE_DIR}/{relative_path}");
        self.kubectl_exec("deployment/satori-archiver", &["/bin/ls", "-1", &path])
            .await
            .lines()
            .filter(|line| !line.is_empty())
            .map(ToString::to_string)
            .collect()
    }

    /// Stop the deployment and remove the namespace.
    pub async fn shutdown(mut self) {
        if self.stopped {
            return;
        }

        if let Some(tilt) = self.tilt.take() {
            tilt.stop().await;
        }

        let mut cmd = Command::new("kubectl");
        cmd.args([
            "--context",
            KUBE_CONTEXT,
            "delete",
            "namespace",
            &self.namespace,
            "--wait=false",
        ]);
        let output = cmd.output().await.expect("kubectl should run");
        if !output.status.success() {
            debug!(
                "failed to delete namespace {}: {}",
                self.namespace,
                String::from_utf8_lossy(&output.stderr)
            );
        }

        self.stopped = true;
    }

    async fn kubectl_exec(&self, target: &str, command: &[&str]) -> String {
        let mut cmd = Command::new("kubectl");
        cmd.args([
            "--context",
            KUBE_CONTEXT,
            "--namespace",
            &self.namespace,
            "exec",
            target,
            "--",
        ]);
        cmd.args(command);
        run_command(cmd).await
    }
}

impl Drop for TestEnvironment {
    fn drop(&mut self) {
        if self.stopped {
            return;
        }

        if let Some(mut tilt) = self.tilt.take() {
            tilt.stop_sync();
        }

        let _ = std::process::Command::new("kubectl")
            .args([
                "--context",
                KUBE_CONTEXT,
                "delete",
                "namespace",
                &self.namespace,
                "--wait=false",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

struct TiltProcess {
    child: Child,
    log_tasks: Vec<JoinHandle<()>>,
}

impl TiltProcess {
    async fn start(root: &Path, run_dir: &TempDir, namespace: &str, use_s3: bool) -> Self {
        let integration_tests_dir = root.join("satori-integration-tests");
        let mut cmd = Command::new("tilt");
        cmd.current_dir(&integration_tests_dir)
            .arg("up")
            .arg("--file")
            .arg(integration_tests_dir.join("Tiltfile"))
            .arg("--context")
            .arg(KUBE_CONTEXT)
            .arg("--namespace")
            .arg(namespace)
            .arg("--port")
            .arg((rand::random::<u16>() % 10000 + 20000).to_string())
            .arg("--stream")
            .env("SATORI_WORKSPACE_ROOT", root)
            .env("SATORI_TEST_DIR", run_dir.path())
            .env("SATORI_TEST_NAMESPACE", namespace)
            .env("SATORI_TEST_USE_S3", if use_s3 { "1" } else { "0" })
            .env("SATORI_TEST_GARAGE_ACCESS_KEY", GARAGE_ACCESS_KEY)
            .env("SATORI_TEST_GARAGE_SECRET_KEY", GARAGE_SECRET_KEY)
            .env("SATORI_TEST_GARAGE_REGION", GARAGE_REGION)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().expect("tilt should start");
        let mut log_tasks = Vec::new();

        if let Some(stdout) = child.stdout.take() {
            log_tasks.push(tokio::spawn(async move {
                let mut reader = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    debug!("tilt stdout: {line}");
                }
            }));
        }

        if let Some(stderr) = child.stderr.take() {
            log_tasks.push(tokio::spawn(async move {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    debug!("tilt stderr: {line}");
                }
            }));
        }

        Self { child, log_tasks }
    }

    async fn stop(mut self) {
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
        for task in self.log_tasks.drain(..) {
            task.abort();
        }
    }

    fn stop_sync(&mut self) {
        let _ = self.child.start_kill();
        for task in self.log_tasks.drain(..) {
            task.abort();
        }
    }
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crate should be inside the workspace")
        .to_path_buf()
}

/// Startup script for the in-cluster dummy HLS server.
fn stream_script(params: &DummyStreamParams) -> String {
    if params.is_live() {
        let duration = params.segment_duration().as_secs();
        let count = params.segment_count();

        let script = r##"#!/bin/sh
set -eu
mkdir -p /www
duration=@DURATION@
count=@COUNT@
while true; do
  now="$(date -u +%s)"
  start="$((now - duration * count))"
  i=0
  {
    echo '#EXTM3U'
    echo '#EXT-X-VERSION:4'
    echo "#EXT-X-TARGETDURATION:$((duration * count))"
    while [ "$i" -lt "$count" ]; do
      t="$((start + duration * i))"
      name="$(date -u -d "@$t" +%Y-%m-%dT%H_%M_%S+0000.ts)"
      echo "#EXTINF:$duration.000,"
      echo "$name"
      if [ ! -f "/www/$name" ]; then
        printf 'Dummy MPEG-TS segment\n' > "/www/$name"
      fi
      i="$((i + 1))"
    done
  } > /www/stream.m3u8.tmp
  mv /www/stream.m3u8.tmp /www/stream.m3u8
  sleep 1
done &
exec httpd -f -p 8000 -h /www
"##;

        return script
            .replace("@DURATION@", &duration.to_string())
            .replace("@COUNT@", &count.to_string());
    }

    let playlist = params.playlist();
    let segments = playlist
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'));

    let mut script =
        String::from("#!/bin/sh\nset -eu\nmkdir -p /www\ncat > /www/stream.m3u8 <<'STREAM_EOF'\n");
    script.push_str(&playlist);
    if !playlist.ends_with('\n') {
        script.push('\n');
    }
    script.push_str("STREAM_EOF\n");
    for segment in segments {
        script.push_str(&format!(
            "printf 'Dummy MPEG-TS segment\\n' > '/www/{segment}'\n"
        ));
    }
    script.push_str("exec httpd -f -p 8000 -h /www\n");
    script
}

fn garage_config() -> String {
    let rpc_secret: String = (0..32)
        .map(|_| format!("{:02x}", rand::random::<u8>()))
        .collect();

    format!(
        r#"metadata_dir = "/tmp/meta"
data_dir = "/tmp/data"
db_engine = "sqlite"

replication_factor = 1

rpc_bind_addr = "[::]:3901"
rpc_secret = "{rpc_secret}"

[s3_api]
s3_region = "garage"
api_bind_addr = "[::]:3900"
"#
    )
}

async fn ensure_cluster(root: &Path) {
    let integration_tests_dir = root.join("satori-integration-tests");
    let mut cmd = Command::new("ctlptl");
    cmd.current_dir(&integration_tests_dir);
    cmd.args(["apply", "-f"])
        .arg(integration_tests_dir.join("ctlptl.yaml"));
    let output = run_command(cmd).await;
    debug!("ctlptl apply: {output}");
}

async fn create_bucket(endpoint: &str, timeout: Duration) -> Box<Bucket> {
    let start = Instant::now();

    loop {
        if start.elapsed() > timeout {
            panic!("timed out waiting to create S3 bucket {GARAGE_BUCKET}");
        }

        let result = Bucket::create_with_path_style(
            GARAGE_BUCKET,
            Region::Custom {
                region: GARAGE_REGION.to_string(),
                endpoint: endpoint.to_string(),
            },
            Credentials::new(
                Some(GARAGE_ACCESS_KEY),
                Some(GARAGE_SECRET_KEY),
                None,
                None,
                None,
            )
            .unwrap(),
            BucketConfiguration::default(),
        )
        .await;

        match result {
            Ok(response) => return response.bucket,
            Err(error) => {
                debug!("failed to create S3 bucket: {error}");
                sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

async fn wait_for_service_connectivity(
    namespace: &str,
    source_deployment: &str,
    target_host: &str,
    target_port: u16,
    timeout: Duration,
) {
    let start = Instant::now();
    let command = format!("echo > /dev/tcp/{target_host}/{target_port}");

    loop {
        if start.elapsed() > timeout {
            panic!("timed out connecting from {source_deployment} to {target_host}:{target_port}");
        }

        let mut cmd = Command::new("kubectl");
        cmd.args([
            "--context",
            KUBE_CONTEXT,
            "--namespace",
            namespace,
            "exec",
            &format!("deployment/{source_deployment}"),
            "--",
            "/bin/bash",
            "-c",
            &command,
        ]);

        let output = cmd.output().await.expect("kubectl should run");
        if output.status.success() {
            return;
        }

        sleep(Duration::from_millis(500)).await;
    }
}

async fn wait_for_deployment(namespace: &str, name: &str, timeout: Duration) {
    let start = Instant::now();

    loop {
        if start.elapsed() > timeout {
            panic!("timed out waiting for deployment {name}");
        }

        let mut cmd = Command::new("kubectl");
        cmd.args([
            "--context",
            KUBE_CONTEXT,
            "--namespace",
            namespace,
            "wait",
            "--for=condition=available",
        ])
        .arg(format!("deployment/{name}"))
        .arg("--timeout=5s");

        let output = cmd.output().await.expect("kubectl should run");
        if output.status.success() {
            return;
        }

        debug!(
            "waiting for deployment {name}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        sleep(Duration::from_secs(1)).await;
    }
}

async fn run_command(mut command: Command) -> String {
    let output = command.output().await.expect("command should run");

    if !output.status.success() {
        panic!(
            "command failed with status {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    String::from_utf8_lossy(&output.stdout).into_owned()
}
