//! Runs untrusted JavaScript in an embedded QuickJS engine, in a child process.
//!
//! The child is this same program started with [`WORKER_ARG`], once per run, without the
//! environment variables of the gateway. It has to be a process: a few engine built-ins loop without checking for
//! interrupts (`[].join.call({ length: 2 ** 53 - 1 })`), and only a process can be killed.
//!
//! The code has no file, network, timer, module or environment access. Its only way out is
//! `codemode.<tool>(args)`, which reaches the gateway as a [`ToolRequest`]. The gateway decides
//! what a request may do, so credentials and policy never enter the child.
//!
//! Protocol, one JSON value per line: the gateway writes a [`Job`], then a [`Reply`] for each
//! [`FromWorker::Call`] it reads, until it reads [`FromWorker::Done`].

use futures::stream::{FuturesUnordered, StreamExt};
use rquickjs::prelude::{Async, Func, List};
use rquickjs::{AsyncContext, AsyncRuntime, CatchResultExt, CaughtError, Ctx, Promise};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

const MAX_LOG_LINES: usize = 100;
const MAX_LOG_CHARS: usize = 8_000;
const STACK_BYTES: usize = 256 * 1024;

/// Longest accepted source, in bytes
pub const MAX_CODE_BYTES: usize = 64 * 1024;

/// First command line argument that turns the gateway program into a sandbox
pub const WORKER_ARG: &str = "__codemode-worker";

/// Exit code of a child stopped by its own CPU watchdog
const EXIT_CPU: i32 = 70;

/// How long past its limits a run may take to report before it is stopped by force
const GRACE: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Limits {
    /// Total time, waiting for tools included
    pub timeout: Duration,
    /// Time spent running JavaScript
    pub cpu: Duration,
    pub memory_bytes: usize,
}

impl Limits {
    fn timeout_message(&self) -> String {
        format!("Timed out after {} seconds", self.timeout.as_secs_f32())
    }

    fn cpu_message(&self) -> String {
        format!(
            "CPU limit reached: the code ran for more than {} ms. Move heavy work out of loops",
            self.cpu.as_millis()
        )
    }
}

/// A tool call made by the code. Dropping `reply` fails the call.
pub struct ToolRequest {
    pub name: String,
    /// JSON text of the first argument
    pub arguments: String,
    /// JSON text of the value, or the message of the exception to throw
    pub reply: oneshot::Sender<Result<String, String>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Outcome {
    /// JSON text of the returned value, or an error message
    pub result: Result<String, String>,
    pub logs: Vec<String>,
}

impl Outcome {
    fn failed(message: impl Into<String>) -> Self {
        Self {
            result: Err(message.into()),
            logs: Vec::new(),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Job {
    code: String,
    limits: Limits,
}

#[derive(Serialize, Deserialize)]
enum FromWorker {
    Call {
        id: u64,
        name: String,
        arguments: String,
    },
    Done(Outcome),
}

#[derive(Serialize, Deserialize)]
struct Reply {
    id: u64,
    result: Result<String, String>,
}

/// Time spent inside the engine. Waiting for tools does not count.
struct Meter {
    origin: Instant,
    used_us: AtomicU64,
    /// Start of the current stretch, or `IDLE`
    since_us: AtomicU64,
}

const IDLE: u64 = u64::MAX;

impl Meter {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            origin: Instant::now(),
            used_us: AtomicU64::new(0),
            since_us: AtomicU64::new(IDLE),
        })
    }

    fn now_us(&self) -> u64 {
        self.origin.elapsed().as_micros() as u64
    }

    fn used(&self) -> Duration {
        let current = match self.since_us.load(Ordering::SeqCst) {
            IDLE => 0,
            since => self.now_us().saturating_sub(since),
        };
        Duration::from_micros(self.used_us.load(Ordering::SeqCst) + current)
    }

    fn measure<T>(&self, work: impl FnOnce() -> T) -> T {
        let since = self.now_us();
        self.since_us.store(since, Ordering::SeqCst);
        let out = work();
        self.since_us.store(IDLE, Ordering::SeqCst);
        self.used_us
            .fetch_add(self.now_us().saturating_sub(since), Ordering::SeqCst);
        out
    }
}

/// Defines `codemode` and `console`, then takes the host functions out of the global scope.
const PRELUDE: &str = r#"(() => {
  const call = globalThis.__call, log = globalThis.__log;
  delete globalThis.__call; delete globalThis.__log;
  const text = v => {
    if (typeof v === 'string') return v;
    if (v instanceof Error) return String(v);
    try { return JSON.stringify(v) ?? String(v); } catch { return String(v); }
  };
  const print = (...args) => { log(args.map(text).join(' ')); };
  globalThis.console = Object.freeze({ log: print, info: print, warn: print, error: print, debug: print });
  globalThis.codemode = new Proxy(Object.freeze({}), {
    // `then` must stay undefined, or awaiting `codemode` itself would call a tool.
    get: (_, name) => typeof name !== 'string' || name === 'then' ? undefined : async args => {
      const [ok, value] = await call(name, JSON.stringify(args ?? {}) ?? '{}');
      if (!ok) throw new Error(value);
      return JSON.parse(value);
    },
  });
})()"#;

/// Strip a Markdown code fence and trailing semicolons
fn clean(code: &str) -> &str {
    let mut code = code.trim();
    if let Some(rest) = code.strip_prefix("```") {
        let body = rest.split_once('\n').map_or("", |(_, body)| body);
        code = body.trim_end().strip_suffix("```").unwrap_or(body).trim();
    }
    code.trim_end_matches([';', ' ', '\n', '\r', '\t'])
}

fn describe(err: CaughtError<'_>, memory_mb: usize) -> String {
    match err {
        CaughtError::Exception(e) => {
            let message = e.message().unwrap_or_default();
            let name = e
                .as_object()
                .get::<_, String>("name")
                .unwrap_or_else(|_| "Error".into());
            if message == "out of memory" {
                return format!("Out of memory: the code may use up to {memory_mb} MB");
            }
            format!("{name}: {message}")
        }
        // QuickJS throws `null` when it has no memory left to build an error object.
        CaughtError::Value(v) if v.is_null() => {
            format!("The code threw null, or ran out of memory (limit {memory_mb} MB)")
        }
        CaughtError::Value(v) => {
            let text = v
                .ctx()
                .json_stringify(v.clone())
                .ok()
                .flatten()
                .and_then(|s| s.to_string().ok());
            format!("Uncaught {}", text.unwrap_or_else(|| "value".into()))
        }
        CaughtError::Error(e) => e.to_string(),
    }
}

/// Parse `code` as an expression (an async function, usually) or as a function body, and start it.
///
/// The second form is tried only after a `SyntaxError`, which means nothing ran. Other errors
/// come out here when a limit stops the code before its first `await`.
fn start<'js>(ctx: &Ctx<'js>, code: &str, memory_mb: usize) -> Result<Promise<'js>, String> {
    let expression = format!(
        "(async () => {{ let v = (\n{code}\n); if (typeof v === 'function') v = v(); v = await v; return JSON.stringify(v) ?? 'null'; }})()"
    );
    let first = match ctx.eval::<Promise, _>(expression).catch(ctx) {
        Ok(p) => return Ok(p),
        Err(e) => describe(e, memory_mb),
    };
    if !first.starts_with("SyntaxError") {
        return Err(first);
    }
    let body = format!(
        "(async () => {{ const v = await (async () => {{\n{code}\n}})(); return JSON.stringify(v) ?? 'null'; }})()"
    );
    ctx.eval::<Promise, _>(body).catch(ctx).map_err(|e| {
        let looks_like_function = ["async", "(", "function"]
            .iter()
            .any(|p| code.starts_with(p));
        if looks_like_function {
            first
        } else {
            describe(e, memory_mb)
        }
    })
}

async fn run(
    code: &str,
    limits: Limits,
    calls: mpsc::Sender<ToolRequest>,
    meter: &Arc<Meter>,
) -> Outcome {
    if code.len() > MAX_CODE_BYTES {
        return Outcome::failed(format!("The code is longer than {MAX_CODE_BYTES} bytes"));
    }
    let code = clean(code);
    if code.is_empty() {
        return Outcome::failed("The code is empty");
    }
    let memory_mb = limits.memory_bytes >> 20;
    let logs = Rc::new(RefCell::new(Vec::<String>::new()));
    let deadline = Instant::now() + limits.timeout;
    let over_cpu = Arc::new(AtomicBool::new(false));

    let work = {
        let (meter, over_cpu, logs) = (meter.clone(), over_cpu.clone(), logs.clone());
        async move {
            let rt = AsyncRuntime::new().map_err(|e| e.to_string())?;
            rt.set_memory_limit(limits.memory_bytes).await;
            rt.set_max_stack_size(STACK_BYTES).await;
            rt.set_interrupt_handler(Some(Box::new(move || {
                // Stays set, so code that catches the interruption is stopped again.
                if meter.used() > limits.cpu {
                    over_cpu.store(true, Ordering::SeqCst);
                }
                over_cpu.load(Ordering::SeqCst) || Instant::now() > deadline
            })))
            .await;
            let ctx = AsyncContext::full(&rt).await.map_err(|e| e.to_string())?;
            let started = ctx.async_with(async |ctx| {
                let globals = ctx.globals();
                let call = move |name: String, arguments: String| {
                    let calls = calls.clone();
                    async move {
                        let (reply, answer) = oneshot::channel();
                        let request = ToolRequest {
                            name,
                            arguments,
                            reply,
                        };
                        let answer = match calls.send(request).await {
                            Ok(()) => answer.await.ok(),
                            Err(_) => None,
                        };
                        match answer {
                            Some(Ok(value)) => List((true, value)),
                            Some(Err(message)) => List((false, message)),
                            None => List((false, "The execution has ended".to_string())),
                        }
                    }
                };
                let log = move |line: String| {
                    let mut logs = logs.borrow_mut();
                    let used: usize = logs.iter().map(|l| l.chars().count()).sum();
                    if logs.len() < MAX_LOG_LINES && used < MAX_LOG_CHARS {
                        logs.push(line.chars().take(MAX_LOG_CHARS - used).collect());
                    }
                };
                let setup = globals
                    .set("__call", Func::from(Async(call)))
                    .and_then(|()| globals.set("__log", Func::from(log)))
                    .and_then(|()| ctx.eval::<(), _>(PRELUDE));
                if let Err(e) = setup.catch(&ctx) {
                    return Err(describe(e, memory_mb));
                }
                let promise = start(&ctx, code, memory_mb)?;
                promise
                    .into_future::<String>()
                    .await
                    .catch(&ctx)
                    .map_err(|e| describe(e, memory_mb))
            });
            started.await.unwrap_or_else(|_| {
                Err(format!(
                    "The engine stopped, most likely out of memory (limit {memory_mb} MB)"
                ))
            })
        }
    };

    let mut work = Box::pin(work);
    let metered = std::future::poll_fn(|cx| meter.measure(|| work.as_mut().poll(cx)));
    let result = match tokio::time::timeout_at(deadline.into(), metered).await {
        _ if over_cpu.load(Ordering::SeqCst) => Err(limits.cpu_message()),
        Err(_) => Err(limits.timeout_message()),
        Ok(Err(_)) if Instant::now() > deadline => Err(limits.timeout_message()),
        Ok(r) => r,
    };
    let logs = logs.take();
    Outcome { result, logs }
}

fn send_line(message: &impl Serialize) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    let mut out = std::io::stdout().lock();
    out.write_all(&line)?;
    out.flush()
}

async fn worker() -> std::io::Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let Some(job) = lines.next_line().await? else {
        return Ok(());
    };
    let Job { code, limits } = serde_json::from_str(&job)?;
    let meter = Meter::new();
    let watched = meter.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(50));
        if watched.used() > limits.cpu + GRACE {
            std::process::exit(EXIT_CPU);
        }
    });

    let (tx, mut rx) = mpsc::channel(64);
    let run = run(&code, limits, tx, &meter);
    tokio::pin!(run);
    let mut waiting = HashMap::new();
    let mut next_id = 0;
    loop {
        tokio::select! {
            outcome = &mut run => return send_line(&FromWorker::Done(outcome)),
            Some(ToolRequest { name, arguments, reply }) = rx.recv() => {
                next_id += 1;
                waiting.insert(next_id, reply);
                send_line(&FromWorker::Call { id: next_id, name, arguments })?;
            }
            line = lines.next_line() => {
                // End of input: the gateway is gone.
                let Some(line) = line? else { return Ok(()) };
                let Reply { id, result } = serde_json::from_str(&line)?;
                if let Some(reply) = waiting.remove(&id) {
                    let _ = reply.send(result);
                }
            }
        }
    }
}

/// Entry point of the child process
pub fn worker_main() -> ! {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        // Exit before the runtime is dropped: dropping it waits for the thread that reads
        // standard input.
        Ok(rt) => std::process::exit(i32::from(rt.block_on(worker()).is_err())),
        Err(_) => std::process::exit(1),
    }
}

/// This program, to be started as the sandbox
pub fn default_program() -> PathBuf {
    // On Linux this link keeps working after the file was replaced by an upgrade.
    if cfg!(target_os = "linux") {
        return "/proc/self/exe".into();
    }
    std::env::current_exe().unwrap_or_else(|_| "open-gateway".into())
}

/// Run `code` in a child process that ends with the returned future, dropped or finished
pub async fn execute(
    program: &Path,
    code: &str,
    limits: Limits,
    calls: mpsc::Sender<ToolRequest>,
) -> Outcome {
    let mut command = tokio::process::Command::new(program);
    command
        .arg(WORKER_ARG)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    // Only what the operating system needs to load the program
    for name in ["SystemRoot", "LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => return Outcome::failed(format!("Could not start the sandbox: {e}")),
    };
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Outcome::failed("Could not talk to the sandbox");
    };

    // Written by a separate future: waiting for a full pipe while the child waits for the other
    // one would block both.
    let (to_child, mut outgoing) = mpsc::unbounded_channel::<String>();
    let writer = async move {
        while let Some(line) = outgoing.recv().await {
            if stdin.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
        std::future::pending::<()>().await
    };
    let send = |message: String| {
        let _ = to_child.send(message + "\n");
    };
    let job = Job {
        code: code.into(),
        limits,
    };
    send(serde_json::to_string(&job).unwrap_or_default());

    let reader = async {
        let mut lines = BufReader::new(stdout).lines();
        let mut answers = FuturesUnordered::new();
        loop {
            tokio::select! {
                line = lines.next_line() => {
                    let Ok(Some(line)) = line else { return None };
                    match serde_json::from_str(&line) {
                        Ok(FromWorker::Done(outcome)) => return Some(outcome),
                        Ok(FromWorker::Call { id, name, arguments }) => {
                            let (reply, answer) = oneshot::channel();
                            let request = ToolRequest { name, arguments, reply };
                            if calls.send(request).await.is_ok() {
                                answers.push(async move { (id, answer.await) });
                            }
                        }
                        Err(_) => return None,
                    }
                }
                Some((id, answer)) = answers.next(), if !answers.is_empty() => {
                    let result = answer.unwrap_or_else(|_| Err("The tool call was dropped".into()));
                    send(serde_json::to_string(&Reply { id, result }).unwrap_or_default());
                }
            }
        }
    };
    let talk = async {
        tokio::select! {
            outcome = reader => outcome,
            () = writer => None,
        }
    };
    match tokio::time::timeout(limits.timeout + 2 * GRACE, talk).await {
        Err(_) => Outcome::failed(limits.timeout_message()),
        Ok(Some(outcome)) => outcome,
        Ok(None) => match child.wait().await.ok().and_then(|s| s.code()) {
            Some(EXIT_CPU) => Outcome::failed(limits.cpu_message()),
            _ => Outcome::failed("The sandbox ended unexpectedly"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const LIMITS: Limits = Limits {
        timeout: Duration::from_millis(1500),
        cpu: Duration::from_millis(300),
        memory_bytes: 16 << 20,
    };

    /// Tools answer `{name, args}` after 40 ms; `fail` throws.
    async fn run_code(code: &str) -> (Result<Value, String>, Vec<String>) {
        let (tx, mut rx) = mpsc::channel::<ToolRequest>(8);
        tokio::spawn(async move {
            while let Some(req) = rx.recv().await {
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    let args: Value = serde_json::from_str(&req.arguments).unwrap();
                    let _ = req.reply.send(if req.name == "fail" {
                        Err("tool said no".into())
                    } else {
                        Ok(json!({ "name": req.name, "args": args }).to_string())
                    });
                });
            }
        });
        let out = run(code, LIMITS, tx, &Meter::new()).await;
        (
            out.result.map(|s| serde_json::from_str(&s).unwrap()),
            out.logs,
        )
    }

    #[tokio::test]
    async fn runs_functions_expressions_bodies_and_fences() {
        for code in [
            "async () => (await codemode.t({ a: 1 })).args.a",
            "async () => (await codemode.t({ a: 1 })).args.a;",
            "```js\nasync () => (await codemode.t({ a: 1 })).args.a\n```",
            "const r = await codemode.t({ a: 1 });\nreturn r.args.a;",
            "() => 1",
            "1",
        ] {
            assert_eq!(run_code(code).await.0, Ok(json!(1)), "{code}");
        }
        assert_eq!(run_code("async () => {}").await.0, Ok(Value::Null));
        assert_eq!(
            run_code("async () => (await codemode['a-b']()).name")
                .await
                .0,
            Ok(json!("a-b"))
        );
        // Awaiting the namespace itself is not a tool call
        assert_eq!(
            run_code("async () => typeof (await codemode)").await.0,
            Ok(json!("object"))
        );
    }

    #[tokio::test]
    async fn calls_run_in_parallel_and_errors_can_be_caught() {
        let started = Instant::now();
        let (out, logs) = run_code(
            "async () => {
               const r = await Promise.all([1,2,3,4,5,6,7,8].map(i => codemode.t({ i })));
               try { await codemode.fail() } catch (e) { console.log('caught', e.message, { a: 1 }) }
               return r.length }",
        )
        .await;
        assert_eq!(out, Ok(json!(8)));
        assert_eq!(logs, vec![r#"caught tool said no {"a":1}"#]);
        assert!(started.elapsed() < Duration::from_millis(320));
        assert_eq!(
            run_code("async () => codemode.fail()").await.0,
            Err("Error: tool said no".into())
        );
    }

    #[tokio::test]
    async fn limits_stop_runaway_code() {
        for (code, expected) in [
            ("async () => { while (true) {} }", "CPU limit"),
            (
                "async () => { while (true) { try { while (true) {} } catch {} } }",
                "CPU limit",
            ),
            ("async () => { while (true) await null }", "CPU limit"),
            // Stopped after a call, before a call, and in the function body form
            (
                "async () => { await codemode.t(); while (true) {} }",
                "CPU limit",
            ),
            ("await codemode.t(); while (true) {}", "CPU limit"),
            (
                "async () => /^(a+)+$/.test('a'.repeat(40) + 'b')",
                "CPU limit",
            ),
            ("async () => new Promise(() => {})", "Timed out"),
            (
                "async () => { const a = []; while (true) a.push('x'.repeat(1e6) + a.length) }",
                "emory",
            ),
            (
                "async () => { const f = () => f() + 1; return f() }",
                "call stack",
            ),
        ] {
            let started = Instant::now();
            let out = run_code(code).await.0;
            let err = out.expect_err(code);
            assert!(err.contains(expected), "{code}: {err}");
            assert!(started.elapsed() < Duration::from_secs(3), "{code}");
        }
    }

    #[tokio::test]
    async fn stopped_code_is_not_started_again() {
        let (_, logs) = run_code("async () => { console.log('started'); while (true) {} }").await;
        assert_eq!(logs, ["started"]);
        let (out, logs) = run_code(
            "async () => { console.log('started'); const a = []; while (true) a.push('x'.repeat(1e6) + a.length) }",
        )
        .await;
        assert!(out.is_err());
        assert_eq!(logs, ["started"]);
    }

    #[tokio::test]
    async fn waiting_for_tools_is_not_cpu_time() {
        // 10 calls one after another take 400 ms, above the 300 ms CPU limit
        let (out, _) = run_code(
            "async () => { for (let i = 0; i < 10; i++) await codemode.t(); return 'ok' }",
        )
        .await;
        assert_eq!(out, Ok(json!("ok")));
    }

    #[tokio::test]
    async fn nothing_but_tools_is_reachable() {
        let (out, _) = run_code(
            "async () => ['fetch','require','process','Deno','setTimeout','std','os','__call','__log']
               .filter(n => typeof globalThis[n] !== 'undefined')",
        )
        .await;
        assert_eq!(out, Ok(json!([])));
        assert!(run_code("async () => import('fs')").await.0.is_err());
        // Runs do not share globals
        run_code("async () => { globalThis.leak = 1 }")
            .await
            .0
            .unwrap();
        assert_eq!(
            run_code("async () => typeof leak").await.0,
            Ok(json!("undefined"))
        );
    }

    #[tokio::test]
    async fn errors_name_the_problem() {
        for (code, expected) in [
            (
                "async () => { throw new TypeError('boom') }",
                "TypeError: boom",
            ),
            (
                "async () => { const x: number = 1; return x }",
                "SyntaxError",
            ),
            (
                "async () => { throw { code: 7 } }",
                r#"Uncaught {"code":7}"#,
            ),
            ("async () => missing", "ReferenceError"),
            ("   ", "empty"),
        ] {
            let err = run_code(code).await.0.unwrap_err();
            assert!(err.contains(expected), "{code}: {err}");
        }
        let long = "1".repeat(MAX_CODE_BYTES + 1);
        assert!(run_code(&long).await.0.unwrap_err().contains("longer"));
    }

    #[tokio::test]
    async fn logs_are_capped() {
        let (_, logs) =
            run_code("async () => { for (let i = 0; i < 500; i++) console.log('x'.repeat(200)) }")
                .await;
        assert!(logs.len() <= MAX_LOG_LINES);
        assert!(logs.iter().map(String::len).sum::<usize>() <= MAX_LOG_CHARS);
    }
}
