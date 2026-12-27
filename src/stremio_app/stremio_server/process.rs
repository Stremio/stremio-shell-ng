use crate::stremio_app::constants::{SRV_BUFFER_SIZE, SRV_LOG_SIZE};
use flume::{Receiver, RecvTimeoutError, Sender};
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use url::{Host, Url};

const POLL_INTERVAL: Duration = Duration::from_millis(100);
const READY_PREFIX: &str = "EngineFS server started at ";

#[derive(Debug, PartialEq, Eq)]
pub enum ServerEvent {
    Ready(String),
    Failed(String),
}

struct StartGuard(Arc<AtomicBool>);

impl StartGuard {
    fn acquire(active: &Arc<AtomicBool>) -> Option<Self> {
        active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .ok()
            .map(|_| Self(active.clone()))
    }
}

impl Drop for StartGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

enum Message {
    Start(StartGuard),
    Stop,
    Ready(String),
    OutputClosed,
    OutputError(String),
}

type Logs = Arc<Mutex<VecDeque<String>>>;

pub struct ServerProcess {
    sender: Sender<Message>,
    events: Receiver<ServerEvent>,
    active: Arc<AtomicBool>,
}

impl ServerProcess {
    pub fn new(
        mut command: impl FnMut() -> Result<Command, String> + Send + 'static,
        timeout: Duration,
        notify: impl Fn() + Send + 'static,
    ) -> Self {
        let (sender, receiver) = flume::unbounded();
        let (event_sender, events) = flume::unbounded();
        let worker_sender = sender.clone();
        thread::spawn(move || {
            let emit = |event| {
                if event_sender.send(event).is_ok() {
                    notify();
                }
            };
            while let Ok(message) = receiver.recv() {
                match message {
                    Message::Start(guard) => {
                        let logs = Arc::new(Mutex::new(VecDeque::new()));
                        let result = command().and_then(|mut command| {
                            run_server(
                                &mut command,
                                timeout,
                                &worker_sender,
                                &receiver,
                                &logs,
                                &emit,
                            )
                        });
                        // Release before emitting any terminal event so an immediate retry can acquire.
                        drop(guard);
                        match result {
                            Ok(()) => break,
                            Err(error) => {
                                let logs = logs.lock().unwrap().iter().cloned().collect::<Vec<_>>();
                                let details = if logs.is_empty() {
                                    error
                                } else {
                                    format!("{error}\n\nRecent server output:\n{}", logs.join("\n"))
                                };
                                emit(ServerEvent::Failed(details));
                            }
                        }
                    }
                    Message::Stop => break,
                    // All readers from the previous attempt have finished before retrying.
                    _ => {}
                }
            }
        });
        Self {
            sender,
            events,
            active: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn start(&self) {
        let Some(guard) = StartGuard::acquire(&self.active) else {
            eprintln!("Stremio server is already starting or running.");
            return;
        };
        self.sender.send(Message::Start(guard)).ok();
    }

    pub fn events(&self) -> impl Iterator<Item = ServerEvent> + '_ {
        self.events.try_iter()
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        self.sender.send(Message::Stop).ok();
    }
}

fn run_server(
    command: &mut Command,
    timeout: Duration,
    sender: &Sender<Message>,
    receiver: &Receiver<Message>,
    logs: &Logs,
    emit: &impl Fn(ServerEvent),
) -> Result<(), String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("Cannot execute stremio-runtime: {error}"))?;

    #[cfg(windows)]
    let job = match super::job::ChildJob::assign(&child) {
        Ok(job) => job,
        Err(error) => {
            child.kill().ok();
            child.wait().ok();
            return Err(format!("Cannot supervise stremio-runtime: {error}"));
        }
    };

    let stdout = child.stdout.take().expect("Piped server stdout");
    let stderr = child.stderr.take().expect("Piped server stderr");
    let stdout_sender = sender.clone();
    let stdout_logs = logs.clone();
    let stdout_thread =
        thread::spawn(move || read_output(stdout, true, &stdout_sender, &stdout_logs));
    let stderr_sender = sender.clone();
    let stderr_logs = logs.clone();
    let stderr_thread =
        thread::spawn(move || read_output(stderr, false, &stderr_sender, &stderr_logs));

    let mut deadline = Some(Instant::now() + timeout);
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Err(format!("The streaming server exited ({status}).")),
            Err(error) => {
                break Err(format!(
                    "Cannot read the streaming server exit status: {error}"
                ))
            }
            Ok(None) => {}
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            break Err(format!(
                "The streaming server did not start within {} seconds.",
                timeout.as_secs()
            ));
        }

        let wait = deadline
            .map(|deadline| {
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(POLL_INTERVAL)
            })
            .unwrap_or(POLL_INTERVAL);
        match receiver.recv_timeout(wait) {
            Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => break Ok(()),
            Ok(Message::Ready(endpoint)) if deadline.take().is_some() => {
                emit(ServerEvent::Ready(endpoint));
            }
            Ok(Message::OutputClosed) if deadline.is_some() => {
                break Err("The streaming server closed its startup output before reporting an HTTP endpoint.".to_string());
            }
            Ok(Message::OutputError(error)) => break Err(error),
            Ok(_) | Err(RecvTimeoutError::Timeout) => {}
        }
    };

    // Finish cleanup before reporting failure, so Retry cannot overlap two servers.
    #[cfg(windows)]
    drop(job);
    child.kill().ok();
    child.wait().ok();
    stdout_thread.join().ok();
    stderr_thread.join().ok();
    result
}

fn read_output(output: impl Read, stdout: bool, sender: &Sender<Message>, logs: &Logs) {
    for line in BufReader::with_capacity(SRV_BUFFER_SIZE, output).lines() {
        let line = match line {
            Ok(line) => line,
            Err(error) => {
                let stream = if stdout { "stdout" } else { "stderr" };
                sender
                    .send(Message::OutputError(format!(
                        "Cannot read server {stream}: {error}"
                    )))
                    .ok();
                return;
            }
        };
        if stdout {
            writeln!(std::io::stdout(), "{line}").ok();
        } else {
            writeln!(std::io::stderr(), "{line}").ok();
        }
        {
            let mut logs = logs.lock().unwrap();
            logs.push_back(line.clone());
            if logs.len() > SRV_LOG_SIZE {
                logs.pop_front();
            }
        }
        if stdout {
            if let Some(endpoint) = line.strip_prefix(READY_PREFIX) {
                let message = match parse_endpoint(endpoint) {
                    Some(endpoint) => Message::Ready(endpoint),
                    None => Message::OutputError(format!(
                        "The streaming server reported an invalid HTTP endpoint: {endpoint}"
                    )),
                };
                sender.send(message).ok();
            }
        }
    }
    if stdout {
        sender.send(Message::OutputClosed).ok();
    }
}

fn parse_endpoint(endpoint: &str) -> Option<String> {
    let url = Url::parse(endpoint).ok()?;
    let loopback = match url.host()? {
        Host::Ipv4(address) => address.is_loopback(),
        Host::Ipv6(address) => address.is_loopback(),
        Host::Domain(host) => host == "localhost",
    };
    (url.scheme() == "http"
        && loopback
        && url.port().is_some_and(|port| port != 0)
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none())
    .then(|| url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        net::TcpListener,
        path::PathBuf,
        sync::{atomic::AtomicUsize, Barrier},
    };

    const TEST_TIMEOUT: Duration = Duration::from_secs(10);
    const HTTP_SERVER: &str = r#"
        const server = require('net').createServer();
        server.listen(0, '127.0.0.1', () => {
            console.log('EngineFS server started at http://127.0.0.1:' + server.address().port);
        });
    "#;

    fn runtime() -> PathBuf {
        if cfg!(windows) {
            let directory = if cfg!(target_arch = "aarch64") {
                "bin-arm64"
            } else {
                "bin"
            };
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join(directory)
                .join("stremio-runtime.exe")
        } else {
            PathBuf::from("node")
        }
    }

    fn script_command(script: &str) -> Command {
        let mut command = Command::new(runtime());
        command.args(["-e", script]);
        command
    }

    fn start_script(script: &'static str, timeout: Duration) -> ServerProcess {
        let process = ServerProcess::new(move || Ok(script_command(script)), timeout, || {});
        process.start();
        process
    }

    fn ready(process: &ServerProcess) -> String {
        match process.events.recv_timeout(TEST_TIMEOUT).unwrap() {
            ServerEvent::Ready(endpoint) => endpoint,
            event => panic!("Expected readiness, got {:?}", event),
        }
    }

    fn failed(process: &ServerProcess) -> String {
        match process.events.recv_timeout(TEST_TIMEOUT).unwrap() {
            ServerEvent::Failed(details) => details,
            event => panic!("Expected failure, got {:?}", event),
        }
    }

    fn assert_port_released(endpoint: &str) {
        let port = Url::parse(endpoint).unwrap().port().unwrap();
        let deadline = Instant::now() + TEST_TIMEOUT;
        loop {
            if TcpListener::bind(("127.0.0.1", port)).is_ok() {
                return;
            }
            assert!(Instant::now() < deadline, "Server still owns port {}", port);
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn reports_spawn_failure() {
        let process = ServerProcess::new(
            || Ok(Command::new(runtime().join("missing-runtime.exe"))),
            TEST_TIMEOUT,
            || {},
        );
        process.start();
        assert!(failed(&process).contains("Cannot execute stremio-runtime"));
    }

    #[test]
    fn reads_split_readiness_once() {
        let process = start_script(
            r#"
            process.stdout.write('EngineFS server started at http://127.');
            setTimeout(() => {
                console.log('0.0.1:11471');
                console.log('EngineFS server started at http://127.0.0.1:11472');
            }, 150);
            setInterval(() => {}, 1000);
        "#,
            TEST_TIMEOUT,
        );
        assert_eq!(ready(&process), "http://127.0.0.1:11471/");
        assert!(matches!(
            process.events.recv_timeout(Duration::from_millis(200)),
            Err(RecvTimeoutError::Timeout)
        ));
    }

    #[test]
    fn rejects_invalid_readiness() {
        let process = start_script(
            r#"
            console.log('EngineFS server started at http://127.');
            setInterval(() => {}, 1000);
        "#,
            TEST_TIMEOUT,
        );
        assert!(failed(&process).contains("invalid HTTP endpoint"));
    }

    #[test]
    fn reports_exit_before_readiness_with_stderr() {
        let process = start_script(
            r#"
            process.stderr.write('Startup fixture failed\n', () => process.exit(7));
        "#,
            TEST_TIMEOUT,
        );
        let error = failed(&process);
        assert!(error.contains("Startup fixture failed"), "{}", error);
        assert!(
            error.contains("exited") || error.contains("closed its startup output"),
            "{}",
            error
        );
    }

    #[test]
    fn times_out_live_server_and_can_retry() {
        let mut first = true;
        let process = ServerProcess::new(
            move || {
                let script = if first {
                    r#"
                    for (let port = 11470; port <= 11474; port++) {
                        console.error('Error: listen EACCES: permission denied 0.0.0.0:' + port);
                    }
                    setInterval(() => {}, 1000);
                "#
                } else {
                    HTTP_SERVER
                };
                first = false;
                Ok(script_command(script))
            },
            Duration::from_secs(2),
            || {},
        );
        process.start();
        let error = failed(&process);
        assert!(
            error.contains("did not start within 2 seconds"),
            "{}",
            error
        );
        assert!(
            error.contains("EACCES") && error.contains("11474"),
            "{}",
            error
        );
        process.start();
        let endpoint = ready(&process);
        drop(process);
        assert_port_released(&endpoint);
    }

    #[test]
    fn reports_exit_after_readiness() {
        let process = start_script(
            r#"
            console.log('EngineFS server started at http://127.0.0.1:11470');
            setTimeout(() => process.exit(7), 500);
        "#,
            TEST_TIMEOUT,
        );
        ready(&process);
        assert!(failed(&process).contains("exited"));
    }

    #[test]
    fn stopping_releases_the_listener() {
        let process = start_script(HTTP_SERVER, TEST_TIMEOUT);
        let endpoint = ready(&process);
        drop(process);
        assert_port_released(&endpoint);
    }

    #[cfg(windows)]
    #[test]
    fn parent_exit_cleans_up_descendants_with_inherited_output() {
        let script = format!(
            r#"
            require('child_process').spawn(process.execPath, ['-e', {}], {{ stdio: 'inherit' }});
            setTimeout(() => process.exit(7), 1000);
        "#,
            serde_json::to_string(HTTP_SERVER).unwrap()
        );
        let process = ServerProcess::new(move || Ok(script_command(&script)), TEST_TIMEOUT, || {});
        process.start();
        let endpoint = ready(&process);
        assert!(failed(&process).contains("exited"));
        assert_port_released(&endpoint);
    }

    #[test]
    fn start_guard_rejects_sequential_acquire() {
        let active = Arc::new(AtomicBool::new(false));
        let first = StartGuard::acquire(&active);
        assert!(first.is_some());
        assert!(StartGuard::acquire(&active).is_none());
        drop(first);
    }

    #[test]
    fn start_guard_allows_only_one_concurrent_acquire() {
        const THREADS: usize = 8;
        let active = Arc::new(AtomicBool::new(false));
        let start_barrier = Arc::new(Barrier::new(THREADS));
        let hold_barrier = Arc::new(Barrier::new(THREADS));
        let winners = Arc::new(AtomicUsize::new(0));

        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let active = active.clone();
                let start_barrier = start_barrier.clone();
                let hold_barrier = hold_barrier.clone();
                let winners = winners.clone();
                thread::spawn(move || {
                    start_barrier.wait();
                    let guard = StartGuard::acquire(&active);
                    if guard.is_some() {
                        winners.fetch_add(1, Ordering::SeqCst);
                    }
                    // Keep the winning guard alive until every thread has attempted acquire.
                    hold_barrier.wait();
                    drop(guard);
                })
            })
            .collect();

        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(winners.load(Ordering::SeqCst), 1);
        assert!(!active.load(Ordering::Acquire));
    }

    #[test]
    fn start_guard_releases_on_drop_for_restart() {
        let active = Arc::new(AtomicBool::new(false));
        let first = StartGuard::acquire(&active);
        assert!(first.is_some());
        assert!(StartGuard::acquire(&active).is_none());
        drop(first);
        let second = StartGuard::acquire(&active);
        assert!(second.is_some());
        assert!(StartGuard::acquire(&active).is_none());
    }

    #[test]
    fn concurrent_start_calls_run_once_and_allow_retry_after_failure() {
        const THREADS: usize = 8;
        let attempts = Arc::new(AtomicUsize::new(0));
        let (release_tx, release_rx) = flume::bounded::<()>(1);
        let command_attempts = attempts.clone();
        let process = Arc::new(ServerProcess::new(
            move || {
                command_attempts.fetch_add(1, Ordering::SeqCst);
                let _ = release_rx.recv_timeout(TEST_TIMEOUT);
                Err("Simulated startup failure".to_string())
            },
            TEST_TIMEOUT,
            || {},
        ));

        let barrier = Arc::new(Barrier::new(THREADS));
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                let process = process.clone();
                let barrier = barrier.clone();
                thread::spawn(move || {
                    barrier.wait();
                    process.start();
                })
            })
            .collect();

        for handle in handles {
            handle.join().unwrap();
        }

        release_tx.send(()).unwrap();
        assert!(failed(&process).contains("Simulated startup failure"));
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(matches!(
            process.events.recv_timeout(Duration::from_millis(150)),
            Err(RecvTimeoutError::Timeout)
        ));

        // Guard was released before ServerEvent::Failed, so retry must succeed immediately.
        process.start();
        release_tx.send(()).unwrap();
        assert!(failed(&process).contains("Simulated startup failure"));
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }
}
