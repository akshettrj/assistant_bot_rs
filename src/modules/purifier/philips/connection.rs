//! One connection per purifier: a task owns the socket, keeps the status
//! observation alive and serves the writes, because the device only serves
//! one client (a second observation evicts the first).
//!
//! The task:
//! - syncs the counter and registers the observation;
//! - renews it every Max-Age, re-registers if the first answer is late, and
//!   rebuilds the connection after `missed_renewals` Max-Ages of silence;
//! - writes with a fresh counter, re-syncing and retrying when the device
//!   refuses;
//! - skips corrupted frames, which some firmware sends;
//! - waits with a backoff while the device is unreachable.

use std::{future::Future, io, sync::Arc, time::Duration};

use futures::stream::BoxStream;
use serde_json::{Map, Value, json};
use tokio::{
    sync::{broadcast, mpsc, oneshot, watch},
    task::AbortHandle,
    time::{Instant, sleep, sleep_until, timeout, timeout_at},
};

use super::{
    CONTROL_PATH, STATUS_PATH, SYNC_PATH,
    coap::{Kind, Message, code, option},
    crypto, random_token, random_u32,
};

/// The keys the device reports, e.g. `{"D03102": 1, "D03221": 12}`.
pub type Reported = Map<String, Value>;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConnectionError {
    #[error("couldn't reach the purifier: {0}")]
    Unreachable(String),

    #[error("the purifier refused the change: {0}")]
    Refused(String),
}

#[derive(Clone, Copy, Debug)]
pub struct Timings {
    /// How long to wait for the answer to a sync or a write.
    pub reply: Duration,
    /// Re-register when the first notification takes longer.
    pub first_frame: Duration,
    /// The renewal period when the device sends no Max-Age.
    pub default_max_age: Duration,
    /// Max-Ages of silence before the connection is rebuilt.
    pub missed_renewals: u32,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    /// Writes refused before giving up, each after a re-sync.
    pub write_attempts: u32,
    /// How long [`Connection::status`] waits for the first state.
    pub status_wait: Duration,
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            reply: Duration::from_secs(5),
            first_frame: Duration::from_secs(12),
            default_max_age: Duration::from_secs(60),
            missed_renewals: 3,
            backoff_min: Duration::from_secs(5),
            backoff_max: Duration::from_secs(5 * 60),
            write_attempts: 3,
            status_wait: Duration::from_secs(20),
        }
    }
}

/// Max-Ages below this are raised to it, so a device can't make the task
/// spin.
const MIN_MAX_AGE: Duration = Duration::from_secs(5);

/// A datagram link to the device: UDP, or memory in tests.
pub trait Socket: Send + 'static {
    fn send(&mut self, bytes: Vec<u8>) -> impl Future<Output = io::Result<()>> + Send;

    /// Must be cancel-safe: it is raced against timers.
    fn recv(&mut self) -> impl Future<Output = io::Result<Vec<u8>>> + Send;
}

/// Opens a fresh [`Socket`] for each connection attempt.
pub trait Dialer: Send + Sync + 'static {
    type Socket: Socket;

    fn dial(&self) -> impl Future<Output = io::Result<Self::Socket>> + Send;
}

/// Where the connection stands, with the last state while it's up.
#[derive(Clone, Debug, PartialEq)]
pub enum Link {
    Connecting,
    Up(Reported),
    Down(String),
}

enum Command {
    Write {
        desired: Reported,
        reply: oneshot::Sender<Result<(), ConnectionError>>,
    },
}

/// What the handles and the task share.
struct Shared {
    link: watch::Sender<Link>,
    reports: broadcast::Sender<Reported>,
}

/// Aborts the connection's task when the last handle goes.
struct TaskGuard(AbortHandle);

impl Drop for TaskGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A handle on a purifier's connection. The connection lives as long as the
/// handle.
pub struct Connection {
    commands: mpsc::Sender<Command>,
    shared: Arc<Shared>,
    timings: Timings,
    _task: TaskGuard,
}

impl Connection {
    pub fn open<D: Dialer>(dialer: D, timings: Timings) -> Self {
        let (commands, receiver) = mpsc::channel(8);
        let shared = Arc::new(Shared {
            link: watch::Sender::new(Link::Connecting),
            reports: broadcast::Sender::new(16),
        });
        let task = tokio::spawn(run(dialer, timings, receiver, Arc::clone(&shared)));
        Self {
            commands,
            shared,
            timings,
            _task: TaskGuard(task.abort_handle()),
        }
    }

    /// The device's state, waiting for the connection if it's being made.
    pub async fn status(&self) -> Result<Reported, ConnectionError> {
        let mut link = self.shared.link.subscribe();
        let settled = timeout(
            self.timings.status_wait,
            link.wait_for(|link| !matches!(link, Link::Connecting)),
        )
        .await;
        match settled {
            Ok(Ok(link)) => match &*link {
                Link::Up(reported) => Ok(reported.clone()),
                Link::Down(error) => Err(ConnectionError::Unreachable(error.clone())),
                Link::Connecting => unreachable!("waited for another state"),
            },
            Ok(Err(_)) => Err(ConnectionError::Unreachable("the connection ended".into())),
            Err(_) => Err(ConnectionError::Unreachable("no answer".into())),
        }
    }

    /// Writes `desired` (e.g. `{"D03102": 1}`). The new state follows as a
    /// report.
    pub async fn write(&self, desired: Reported) -> Result<(), ConnectionError> {
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(Command::Write { desired, reply })
            .await
            .map_err(|_| ConnectionError::Unreachable("the connection ended".into()))?;
        answer
            .await
            .unwrap_or_else(|_| Err(ConnectionError::Unreachable("the connection ended".into())))
    }

    /// Every state the device reports from now on (the whole state, merged).
    pub fn watch(&self) -> BoxStream<'static, Reported> {
        let receiver = self.shared.reports.subscribe();
        Box::pin(futures::stream::unfold(
            receiver,
            |mut receiver| async move {
                loop {
                    match receiver.recv().await {
                        Ok(reported) => return Some((reported, receiver)),
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => return None,
                    }
                }
            },
        ))
    }

    /// Where the connection stands.
    pub fn link(&self) -> Link {
        self.shared.link.borrow().clone()
    }
}

/// How a session ended.
enum Ended {
    /// Every handle is gone.
    Closed,
    Failed(ConnectionError),
}

async fn run<D: Dialer>(
    dialer: D,
    timings: Timings,
    mut commands: mpsc::Receiver<Command>,
    shared: Arc<Shared>,
) {
    let mut backoff = timings.backoff_min;
    loop {
        shared.link.send_if_modified(|link| {
            let changed = matches!(link, Link::Up(_));
            if changed {
                *link = Link::Connecting;
            }
            changed
        });
        let error = match Session::open(&dialer, timings, Arc::clone(&shared)).await {
            Ok(mut session) => {
                backoff = timings.backoff_min;
                match session.serve(&mut commands).await {
                    Ended::Closed => return,
                    Ended::Failed(error) => error,
                }
            }
            Err(error) => error,
        };

        tracing::warn!(%error, retry_in = ?backoff, "purifier connection lost");
        shared.link.send_replace(Link::Down(error.to_string()));
        // Writes fail at once while waiting.
        let retry = sleep(backoff);
        tokio::pin!(retry);
        loop {
            tokio::select! {
                () = &mut retry => break,
                command = commands.recv() => match command {
                    None => return,
                    Some(Command::Write { reply, .. }) => {
                        let _ = reply.send(Err(error.clone()));
                    }
                },
            }
        }
        backoff = (backoff * 2).min(timings.backoff_max);
    }
}

/// What woke the session up.
enum Event {
    Command(Option<Command>),
    Frame(io::Result<Vec<u8>>),
    Renew,
    Silent,
}

struct Session<S> {
    socket: S,
    timings: Timings,
    shared: Arc<Shared>,
    /// The client's counter, incremented before each encrypted write.
    counter: u32,
    next_id: u16,
    observe_token: Vec<u8>,
    max_age: Duration,
    registered: Instant,
    last_frame: Instant,
    got_frame: bool,
    state: Reported,
}

impl<S: Socket> Session<S> {
    async fn open<D: Dialer<Socket = S>>(
        dialer: &D,
        timings: Timings,
        shared: Arc<Shared>,
    ) -> Result<Self, ConnectionError> {
        let socket = timeout(timings.reply, dialer.dial())
            .await
            .map_err(|_| unreachable_error("timed out opening the socket"))?
            .map_err(|error| unreachable_error(error.to_string()))?;
        let now = Instant::now();
        let mut session = Self {
            socket,
            timings,
            shared,
            counter: 0,
            next_id: random_u32() as u16,
            observe_token: random_token(),
            max_age: timings.default_max_age,
            registered: now,
            last_frame: now,
            got_frame: false,
            state: Reported::new(),
        };
        session.sync().await?;
        session.register().await?;
        Ok(session)
    }

    async fn serve(&mut self, commands: &mut mpsc::Receiver<Command>) -> Ended {
        loop {
            let renew_at = if self.got_frame {
                self.registered + self.max_age
            } else {
                self.registered + self.timings.first_frame
            };
            let silent_at = self.last_frame + self.max_age * self.timings.missed_renewals;

            let event = tokio::select! {
                command = commands.recv() => Event::Command(command),
                frame = self.socket.recv() => Event::Frame(frame),
                () = sleep_until(renew_at) => Event::Renew,
                () = sleep_until(silent_at) => Event::Silent,
            };

            let result = match event {
                Event::Command(None) => return Ended::Closed,
                Event::Command(Some(Command::Write { desired, reply })) => {
                    let result = self.write(desired).await;
                    let lost = matches!(result, Err(ConnectionError::Unreachable(_)));
                    let _ = reply.send(result.clone());
                    if lost { result } else { Ok(()) }
                }
                Event::Frame(Ok(bytes)) => self.receive(&bytes, None).await.map(|_| ()),
                Event::Frame(Err(error)) => Err(unreachable_error(error.to_string())),
                Event::Renew => self.register().await,
                Event::Silent => Err(unreachable_error(format!(
                    "no news for {:?}",
                    self.last_frame.elapsed()
                ))),
            };
            if let Err(error) = result {
                return Ended::Failed(error);
            }
        }
    }

    fn id(&mut self) -> u16 {
        self.next_id = self.next_id.wrapping_add(1);
        self.next_id
    }

    async fn send(&mut self, message: &Message) -> Result<(), ConnectionError> {
        self.socket
            .send(message.encode())
            .await
            .map_err(|error| unreachable_error(error.to_string()))
    }

    /// Sends `request` and waits for the answer with its token, handling
    /// the notifications that arrive meanwhile.
    async fn exchange(&mut self, request: Message) -> Result<Message, ConnectionError> {
        self.send(&request).await?;
        let deadline = Instant::now() + self.timings.reply;
        loop {
            let bytes = timeout_at(deadline, self.socket.recv())
                .await
                .map_err(|_| unreachable_error(format!("no answer to {}", request.path())))?
                .map_err(|error| unreachable_error(error.to_string()))?;
            if let Some(answer) = self.receive(&bytes, Some(&request.token)).await? {
                return Ok(answer);
            }
        }
    }

    /// Handles a datagram: acknowledges it if needed, applies it if it's a
    /// notification, and returns it if it answers `awaited`.
    async fn receive(
        &mut self,
        bytes: &[u8],
        awaited: Option<&[u8]>,
    ) -> Result<Option<Message>, ConnectionError> {
        let message = match Message::decode(bytes) {
            Ok(message) => message,
            Err(error) => {
                tracing::debug!(%error, "skipping a malformed CoAP message");
                return Ok(None);
            }
        };
        if message.kind == Kind::Confirmable {
            self.send(&Message::ack(message.id)).await?;
        }
        if message.code == code::EMPTY {
            return Ok(None);
        }
        if awaited == Some(message.token.as_slice()) {
            return Ok(Some(message));
        }
        if message.token == self.observe_token {
            self.notification(&message);
        }
        Ok(None)
    }

    fn notification(&mut self, message: &Message) {
        // Any frame shows the device is alive, even a corrupted one.
        self.last_frame = Instant::now();
        self.got_frame = true;
        if let Some(max_age) = message.uint(option::MAX_AGE) {
            self.max_age = Duration::from_secs(max_age.into()).max(MIN_MAX_AGE);
        }

        let reported = String::from_utf8(message.payload.clone())
            .map_err(|_| crypto::FrameError::Utf8)
            .and_then(|frame| crypto::decrypt(&frame))
            .map_err(|error| error.to_string())
            .and_then(|json| parse_reported(&json));
        match reported {
            Ok(reported) => {
                self.state.extend(reported);
                self.shared.link.send_replace(Link::Up(self.state.clone()));
                let _ = self.shared.reports.send(self.state.clone());
            }
            Err(error) => tracing::debug!(%error, "skipping a purifier notification"),
        }
    }

    async fn sync(&mut self) -> Result<(), ConnectionError> {
        let id = self.id();
        let request = Message::request(code::POST, id, random_token(), SYNC_PATH)
            .with_payload(crypto::sync_token());
        let answer = self.exchange(request).await?;
        self.counter = crypto::parse_counter(&String::from_utf8_lossy(&answer.payload))
            .map_err(|error| unreachable_error(format!("bad sync answer: {error}")))?;
        Ok(())
    }

    /// Registers (or renews) the status observation; its notifications
    /// arrive with the observation's token.
    async fn register(&mut self) -> Result<(), ConnectionError> {
        let id = self.id();
        let request = Message::request(code::GET, id, self.observe_token.clone(), STATUS_PATH)
            .with_uint(option::OBSERVE, 0);
        self.registered = Instant::now();
        self.send(&request).await
    }

    async fn write(&mut self, desired: Reported) -> Result<(), ConnectionError> {
        let mut fields = Map::from_iter([
            ("CommandType".to_string(), json!("app")),
            ("DeviceId".to_string(), json!("")),
            ("EnduserId".to_string(), json!("")),
        ]);
        fields.extend(desired);
        let body = json!({ "state": { "desired": fields } }).to_string();

        let mut refusal = String::new();
        for attempt in 0..self.timings.write_attempts.max(1) {
            if attempt > 0 {
                self.sync().await?;
            }
            self.counter = self.counter.wrapping_add(1);
            let id = self.id();
            let request = Message::request(code::POST, id, random_token(), CONTROL_PATH)
                .with_payload(crypto::encrypt(self.counter, &body));
            let answer = self.exchange(request).await?;
            if write_succeeded(&answer.payload) {
                return Ok(());
            }
            refusal = String::from_utf8_lossy(&answer.payload).into_owned();
            tracing::debug!(attempt, %refusal, "the purifier refused a write");
        }
        Err(ConnectionError::Refused(refusal))
    }
}

fn unreachable_error(error: impl Into<String>) -> ConnectionError {
    ConnectionError::Unreachable(error.into())
}

/// The keys of a `{"state": {"reported": {…}}}` body.
fn parse_reported(json: &str) -> Result<Reported, String> {
    let mut body: Value = serde_json::from_str(json).map_err(|error| error.to_string())?;
    match body.pointer_mut("/state/reported").map(Value::take) {
        Some(Value::Object(reported)) => Ok(reported),
        _ => Err("no state.reported".into()),
    }
}

/// Answers to writes are plain JSON, `{"status": "success"}`; some firmware
/// may encrypt them.
fn write_succeeded(payload: &[u8]) -> bool {
    let text = String::from_utf8_lossy(payload);
    let succeeded = |json: &str| {
        serde_json::from_str::<Value>(json)
            .is_ok_and(|answer| answer["status"].as_str() == Some("success"))
    };
    succeeded(&text) || crypto::decrypt(&text).is_ok_and(|json| succeeded(&json))
}

#[cfg(test)]
pub(crate) mod fake {
    //! An in-memory purifier speaking the real protocol.

    use std::sync::Mutex;

    use super::*;

    /// One end of an in-memory datagram link.
    pub struct MemorySocket {
        outgoing: mpsc::UnboundedSender<Vec<u8>>,
        incoming: mpsc::UnboundedReceiver<Vec<u8>>,
    }

    impl Socket for MemorySocket {
        async fn send(&mut self, bytes: Vec<u8>) -> io::Result<()> {
            self.outgoing
                .send(bytes)
                .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))
        }

        async fn recv(&mut self) -> io::Result<Vec<u8>> {
            self.incoming
                .recv()
                .await
                .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))
        }
    }

    fn pair() -> (MemorySocket, MemorySocket) {
        let (a_out, b_in) = mpsc::unbounded_channel();
        let (b_out, a_in) = mpsc::unbounded_channel();
        (
            MemorySocket {
                outgoing: a_out,
                incoming: a_in,
            },
            MemorySocket {
                outgoing: b_out,
                incoming: b_in,
            },
        )
    }

    /// How the fake misbehaves; changeable while it runs.
    #[derive(Debug, Default)]
    pub struct Behaviour {
        /// Ignores everything, as a device that went quiet.
        pub silent: bool,
        /// Writes refused before one is accepted.
        pub refuse_writes: u32,
        /// Corrupts the next notification's digest.
        pub corrupt_next: bool,
        /// Registrations left unanswered, as a slow firmware.
        pub ignore_registrations: u32,
        /// Sends notifications as confirmable messages.
        pub confirmable: bool,
        /// Acknowledgements received (of confirmable notifications).
        pub acks: u32,
    }

    /// What the fake saw.
    #[derive(Debug, Default)]
    pub struct Log {
        pub dials: u32,
        pub syncs: u32,
        pub registrations: u32,
        pub writes: Vec<Reported>,
    }

    #[derive(Clone)]
    pub struct FakePurifier {
        pub state: Arc<Mutex<Reported>>,
        pub behaviour: Arc<Mutex<Behaviour>>,
        pub log: Arc<Mutex<Log>>,
    }

    pub const MAX_AGE: u32 = 60;

    impl Default for FakePurifier {
        fn default() -> Self {
            let state = json!({"D03102": 1, "D0310C": 0, "D03221": 12});
            Self {
                state: Arc::new(Mutex::new(state.as_object().unwrap().clone())),
                behaviour: Arc::default(),
                log: Arc::default(),
            }
        }
    }

    impl FakePurifier {
        pub fn behave(&self, change: impl FnOnce(&mut Behaviour)) {
            change(&mut self.behaviour.lock().unwrap());
        }

        pub fn log<T>(&self, read: impl FnOnce(&Log) -> T) -> T {
            read(&self.log.lock().unwrap())
        }

        fn set(&self, key: &str, value: Value) {
            self.state.lock().unwrap().insert(key.into(), value);
        }

        async fn serve(self, mut socket: MemorySocket, mut pushes: mpsc::UnboundedReceiver<()>) {
            let mut counter: u32 = 0x1000_0000;
            let mut observer: Option<Vec<u8>> = None;
            let mut sequence = 0;
            loop {
                let bytes = tokio::select! {
                    bytes = socket.recv() => match bytes { Ok(bytes) => Some(bytes), Err(_) => return },
                    push = pushes.recv() => { if push.is_none() { return } None }
                };
                if self.behaviour.lock().unwrap().silent {
                    continue;
                }
                let Some(bytes) = bytes else {
                    if let Some(token) = &observer {
                        sequence += 1;
                        counter += 1;
                        self.notify(&mut socket, token, sequence, counter).await;
                    }
                    continue;
                };
                let request = Message::decode(&bytes).unwrap();
                if request.kind == Kind::Acknowledgement {
                    self.behaviour.lock().unwrap().acks += 1;
                    continue;
                }
                let answer = |payload: Vec<u8>| Message {
                    kind: Kind::NonConfirmable,
                    code: code::CONTENT,
                    id: request.id,
                    token: request.token.clone(),
                    options: Vec::new(),
                    payload,
                };
                match request.path().as_str() {
                    SYNC_PATH => {
                        self.log.lock().unwrap().syncs += 1;
                        let reply = answer(crypto::format_counter(counter).into_bytes());
                        let _ = socket.send(reply.encode()).await;
                    }
                    STATUS_PATH => {
                        self.log.lock().unwrap().registrations += 1;
                        let ignore = {
                            let mut behaviour = self.behaviour.lock().unwrap();
                            let ignore = behaviour.ignore_registrations > 0;
                            behaviour.ignore_registrations =
                                behaviour.ignore_registrations.saturating_sub(1);
                            ignore
                        };
                        if ignore {
                            continue;
                        }
                        observer = Some(request.token.clone());
                        sequence += 1;
                        counter += 1;
                        self.notify(&mut socket, &request.token, sequence, counter)
                            .await;
                    }
                    CONTROL_PATH => {
                        let body = crypto::decrypt(std::str::from_utf8(&request.payload).unwrap())
                            .unwrap();
                        let body: Value = serde_json::from_str(&body).unwrap();
                        let desired = body["state"]["desired"].as_object().unwrap().clone();
                        let refuse = {
                            let mut behaviour = self.behaviour.lock().unwrap();
                            let refuse = behaviour.refuse_writes > 0;
                            behaviour.refuse_writes = behaviour.refuse_writes.saturating_sub(1);
                            refuse
                        };
                        self.log.lock().unwrap().writes.push(desired.clone());
                        let status = if refuse { "failed" } else { "success" };
                        let reply = answer(json!({ "status": status }).to_string().into_bytes());
                        let _ = socket.send(reply.encode()).await;
                        if !refuse {
                            self.state.lock().unwrap().extend(
                                desired.into_iter().filter(|(key, _)| key.starts_with('D')),
                            );
                            if let Some(token) = observer.clone() {
                                sequence += 1;
                                counter += 1;
                                self.notify(&mut socket, &token, sequence, counter).await;
                            }
                        }
                    }
                    path => panic!("unexpected request for {path}"),
                }
            }
        }

        async fn notify(
            &self,
            socket: &mut MemorySocket,
            token: &[u8],
            sequence: u32,
            counter: u32,
        ) {
            let state = self.state.lock().unwrap().clone();
            let body = json!({ "state": { "reported": state } }).to_string();
            let mut frame = crypto::encrypt(counter, &body);
            let confirmable = {
                let mut behaviour = self.behaviour.lock().unwrap();
                if std::mem::take(&mut behaviour.corrupt_next) {
                    let other = if &frame[10..11] == "A" { "B" } else { "A" };
                    frame.replace_range(10..11, other);
                }
                behaviour.confirmable
            };
            let message = Message {
                kind: if confirmable {
                    Kind::Confirmable
                } else {
                    Kind::NonConfirmable
                },
                code: code::CONTENT,
                id: sequence as u16,
                token: token.to_vec(),
                options: Vec::new(),
                payload: frame.into_bytes(),
            }
            .with_uint(option::OBSERVE, sequence)
            .with_uint(option::MAX_AGE, MAX_AGE);
            let _ = socket.send(message.encode()).await;
        }
    }

    /// Dials the fake: each dial is a new link, served by a new task.
    #[derive(Clone)]
    pub struct FakeDialer {
        pub purifier: FakePurifier,
        /// Notifies the current link's observer, as a button press would.
        pub pushes: Arc<Mutex<Option<mpsc::UnboundedSender<()>>>>,
    }

    impl FakeDialer {
        pub fn new(purifier: FakePurifier) -> Self {
            Self {
                purifier,
                pushes: Arc::default(),
            }
        }

        /// Changes the state as its buttons would, and notifies.
        pub fn press(&self, key: &str, value: Value) {
            self.purifier.set(key, value);
            if let Some(pushes) = &*self.pushes.lock().unwrap() {
                let _ = pushes.send(());
            }
        }
    }

    impl Dialer for FakeDialer {
        type Socket = MemorySocket;

        async fn dial(&self) -> io::Result<MemorySocket> {
            self.purifier.log.lock().unwrap().dials += 1;
            let (client, device) = pair();
            let (pushes, receiver) = mpsc::unbounded_channel();
            *self.pushes.lock().unwrap() = Some(pushes);
            tokio::spawn(self.purifier.clone().serve(device, receiver));
            Ok(client)
        }
    }
}

#[cfg(test)]
mod tests {
    use futures::StreamExt;

    use super::{fake::*, *};

    fn connect() -> (FakeDialer, Connection) {
        let dialer = FakeDialer::new(FakePurifier::default());
        let connection = Connection::open(dialer.clone(), Timings::default());
        (dialer, connection)
    }

    fn desired(value: Value) -> Reported {
        value.as_object().unwrap().clone()
    }

    #[tokio::test(start_paused = true)]
    async fn reports_the_state() {
        let (dialer, connection) = connect();
        let state = connection.status().await.unwrap();
        assert_eq!(state["D03102"], 1);
        assert_eq!(state["D03221"], 12);
        assert_eq!(
            dialer.purifier.log(|log| (log.syncs, log.registrations)),
            (1, 1)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn writes_and_reports_the_new_state() {
        let (dialer, connection) = connect();
        connection.status().await.unwrap();
        let mut reports = connection.watch();

        connection
            .write(desired(json!({"D0310C": 18})))
            .await
            .unwrap();

        let written = dialer.purifier.log(|log| log.writes.clone());
        assert_eq!(
            written,
            [desired(json!({
                "CommandType": "app", "DeviceId": "", "EnduserId": "", "D0310C": 18
            }))]
        );
        assert_eq!(reports.next().await.unwrap()["D0310C"], 18);
        assert_eq!(connection.status().await.unwrap()["D0310C"], 18);
    }

    #[tokio::test(start_paused = true)]
    async fn changes_from_the_device_are_reported() {
        let (dialer, connection) = connect();
        connection.status().await.unwrap();
        let mut reports = connection.watch();

        dialer.press("D03103", json!(1));
        assert_eq!(reports.next().await.unwrap()["D03103"], 1);
    }

    #[tokio::test(start_paused = true)]
    async fn observations_are_renewed() {
        let (dialer, connection) = connect();
        connection.status().await.unwrap();

        sleep(Duration::from_secs(u64::from(MAX_AGE) * 5 + 1)).await;
        assert_eq!(dialer.purifier.log(|log| log.registrations), 6);
        assert_eq!(dialer.purifier.log(|log| log.dials), 1, "never rebuilt");
    }

    #[tokio::test(start_paused = true)]
    async fn silence_rebuilds_the_connection() {
        let (dialer, connection) = connect();
        connection.status().await.unwrap();

        dialer.purifier.behave(|behaviour| behaviour.silent = true);
        sleep(Duration::from_secs(u64::from(MAX_AGE) * 3 + 1)).await;
        assert!(matches!(connection.link(), Link::Down(_)));
        assert!(matches!(
            connection.status().await,
            Err(ConnectionError::Unreachable(_))
        ));
        assert!(matches!(
            connection.write(desired(json!({"D03102": 0}))).await,
            Err(ConnectionError::Unreachable(_))
        ));

        dialer.purifier.behave(|behaviour| behaviour.silent = false);
        sleep(Duration::from_secs(10 * 60)).await;
        assert!(matches!(connection.link(), Link::Up(_)));
        assert!(dialer.purifier.log(|log| log.dials) >= 2);
    }

    #[tokio::test(start_paused = true)]
    async fn corrupted_frames_are_skipped() {
        let (dialer, connection) = connect();
        dialer
            .purifier
            .behave(|behaviour| behaviour.corrupt_next = true);
        // The first notification is corrupted: unreadable, but alive.
        sleep(Duration::from_secs(1)).await;
        assert_eq!(connection.link(), Link::Connecting);

        dialer.press("D03102", json!(0));
        assert_eq!(connection.status().await.unwrap()["D03102"], 0);
        assert_eq!(dialer.purifier.log(|log| log.dials), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn late_first_answers_are_asked_again() {
        let (dialer, connection) = connect();
        dialer
            .purifier
            .behave(|behaviour| behaviour.ignore_registrations = 1);
        // Answered after the second registration, 12 s in.
        assert_eq!(connection.status().await.unwrap()["D03102"], 1);
        assert_eq!(dialer.purifier.log(|log| log.registrations), 2);
        assert_eq!(dialer.purifier.log(|log| log.dials), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn refused_writes_are_retried_after_a_sync() {
        let (dialer, connection) = connect();
        connection.status().await.unwrap();

        dialer
            .purifier
            .behave(|behaviour| behaviour.refuse_writes = 1);
        connection
            .write(desired(json!({"D03102": 0})))
            .await
            .unwrap();
        assert_eq!(
            dialer.purifier.log(|log| (log.syncs, log.writes.len())),
            (2, 2)
        );

        dialer
            .purifier
            .behave(|behaviour| behaviour.refuse_writes = 5);
        assert!(matches!(
            connection.write(desired(json!({"D03102": 1}))).await,
            Err(ConnectionError::Refused(_))
        ));
        assert!(matches!(connection.link(), Link::Up(_)), "still connected");
    }

    #[tokio::test(start_paused = true)]
    async fn confirmable_notifications_are_acknowledged() {
        let (dialer, connection) = connect();
        dialer
            .purifier
            .behave(|behaviour| behaviour.confirmable = true);
        connection.status().await.unwrap();
        dialer.press("D03102", json!(0));
        assert_eq!(connection.watch().next().await.unwrap()["D03102"], 0);
        assert!(dialer.purifier.behaviour.lock().unwrap().acks >= 1);
    }

    #[tokio::test(start_paused = true)]
    async fn unreachable_purifiers_fail_fast() {
        let dialer = FakeDialer::new(FakePurifier::default());
        dialer.purifier.behave(|behaviour| behaviour.silent = true);
        let connection = Connection::open(dialer.clone(), Timings::default());
        assert!(matches!(
            connection.status().await,
            Err(ConnectionError::Unreachable(_))
        ));
    }

    #[test]
    fn write_answers_are_understood() {
        assert!(write_succeeded(br#"{"status":"success"}"#));
        assert!(!write_succeeded(br#"{"status":"failed"}"#));
        assert!(!write_succeeded(b"garbage"));
        let encrypted = crypto::encrypt(7, r#"{"status":"success"}"#);
        assert!(write_succeeded(encrypted.as_bytes()));
    }

    #[test]
    fn reported_states_are_extracted() {
        assert_eq!(
            parse_reported(r#"{"state":{"reported":{"D03102":1}}}"#),
            Ok(desired(json!({"D03102": 1})))
        );
        assert!(parse_reported(r#"{"state":{}}"#).is_err());
        assert!(parse_reported("nope").is_err());
    }
}
