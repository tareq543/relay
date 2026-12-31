use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    fmt,
    path::Path,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::{Mutex as AsyncMutex, mpsc, oneshot},
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub struct RpcError {
    pub code: Option<i64>,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    fn closed(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
            data: None,
        }
    }
    fn from_value(v: &Value) -> Self {
        Self {
            code: v["code"].as_i64(),
            message: v["message"].as_str().unwrap_or("Unknown ACP error").to_string(),
            data: (!v["data"].is_null()).then(|| v["data"].clone()),
        }
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ACP error")?;
        if let Some(code) = self.code {
            write!(f, " ({code})")?;
        }
        write!(f, ": {}", self.message)?;
        if let Some(data) = self.data.as_ref().filter(|d| !d.is_null()) {
            write!(f, " [{data}]")?;
        }
        Ok(())
    }
}

impl std::error::Error for RpcError {}

struct Inner {
    stdin: AsyncMutex<ChildStdin>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>,
    next_id: AtomicU64,
    child: AsyncMutex<Child>,
    closed: AtomicBool,
    stderr_tail: Mutex<VecDeque<String>>,
}

#[derive(Clone)]
pub struct AcpClient {
    inner: Arc<Inner>,
}

impl Inner {
    fn mark_closed(&self, reason: &str) {
        self.closed.store(true, Ordering::SeqCst);
        let tail = self.stderr_text();
        let message = if tail.is_empty() {
            reason.to_string()
        } else {
            format!("{reason}. Process output: {}", tail)
        };
        let pending: Vec<_> = {
            let mut map = self.pending.lock().unwrap();
            map.drain().map(|(_, tx)| tx).collect()
        };
        for tx in pending {
            let _ = tx.send(Err(RpcError::closed(message.clone())));
        }
    }
    fn stderr_text(&self) -> String {
        let tail = self.stderr_tail.lock().unwrap();
        let mut text = String::new();
        for line in tail.iter() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(line);
        }
        text
    }
}

impl AcpClient {
    pub fn spawn(
        program: &Path,
        args: &[String],
        cwd: Option<&Path>,
    ) -> Result<(AcpClient, mpsc::UnboundedReceiver<Value>)> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .creation_flags(CREATE_NO_WINDOW);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("Could not start {}", program.display()))?;
        let stdin = child.stdin.take().context("Missing ACP stdin")?;
        let stdout = child.stdout.take().context("Missing ACP stdout")?;
        let stderr = child.stderr.take().context("Missing ACP stderr")?;
        let (events_tx, events_rx) = mpsc::unbounded_channel::<Value>();
        let inner = Arc::new(Inner {
            stdin: AsyncMutex::new(stdin),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            child: AsyncMutex::new(child),
            closed: AtomicBool::new(false),
            stderr_tail: Mutex::new(VecDeque::new()),
        });
        let weak = Arc::downgrade(&inner);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                if msg.get("method").is_none() && !msg["id"].is_null() {
                    let Some(id) = msg["id"].as_u64() else {
                        continue;
                    };
                    let tx = inner.pending.lock().unwrap().remove(&id);
                    if let Some(tx) = tx {
                        let result = if msg.get("error").is_some() {
                            Err(RpcError::from_value(&msg["error"]))
                        } else {
                            Ok(msg["result"].clone())
                        };
                        let _ = tx.send(result);
                    }
                } else if msg.get("method").is_some() {
                    let _ = events_tx.send(msg);
                }
            }
            if let Some(inner) = weak.upgrade() {
                inner.mark_closed("ACP process exited unexpectedly");
            }
        });
        let weak = Arc::downgrade(&inner);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let mut tail = inner.stderr_tail.lock().unwrap();
                tail.push_back(line.chars().take(600).collect());
                while tail.len() > 24 {
                    tail.pop_front();
                }
            }
        });
        Ok((AcpClient { inner }, events_rx))
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }

    pub fn stderr_tail(&self) -> String {
        self.inner.stderr_text()
    }

    async fn write_value(&self, value: &Value) -> Result<()> {
        let bytes = serde_json::to_vec(value)?;
        let mut stdin = self.inner.stdin.lock().await;
        let result = async {
            stdin.write_all(&bytes).await?;
            stdin.write_all(b"\n").await?;
            stdin.flush().await
        }
        .await;
        drop(stdin);
        if let Err(e) = result {
            self.inner.closed.store(true, Ordering::SeqCst);
            return Err(anyhow!("Could not write to ACP process: {e}"));
        }
        Ok(())
    }

    pub async fn start_request(
        &self,
        method: &str,
        params: Value,
    ) -> Result<(u64, oneshot::Receiver<Result<Value, RpcError>>)> {
        if self.is_closed() {
            let tail = self.inner.stderr_text();
            let detail = if tail.is_empty() {
                String::new()
            } else {
                format!(" Process output: {tail}")
            };
            return Err(anyhow!("ACP process is not running.{detail}"));
        }
        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.inner.pending.lock().unwrap().insert(id, tx);
        let msg = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        if let Err(e) = self.write_value(&msg).await {
            self.cancel_pending(id);
            return Err(e);
        }
        Ok((id, rx))
    }

    pub fn cancel_pending(&self, id: u64) {
        self.inner.pending.lock().unwrap().remove(&id);
    }

    pub async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let (id, rx) = self.start_request(method, params).await?;
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(e))) => Err(anyhow::Error::new(e)),
            Ok(Err(_)) => Err(anyhow!("ACP connection closed while waiting for {method}")),
            Err(_) => {
                self.cancel_pending(id);
                Err(anyhow!(
                    "Timed out after {}s waiting for ACP method {method}",
                    timeout.as_secs()
                ))
            }
        }
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<()> {
        self.write_value(&json!({"jsonrpc":"2.0","method":method,"params":params}))
            .await
    }

    pub async fn respond(&self, id: &Value, result: Value) -> Result<()> {
        self.write_value(&json!({"jsonrpc":"2.0","id":id,"result":result}))
            .await
    }

    pub async fn respond_error(&self, id: &Value, code: i64, message: &str) -> Result<()> {
        self.write_value(&json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}))
            .await
    }

    pub async fn kill(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        let mut child = self.inner.child.lock().await;
        let _ = child.start_kill();
        drop(child);
        self.inner.mark_closed("ACP process was stopped");
    }

    pub async fn initialize(&self) -> Result<Value> {
        self.request(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": {"readTextFile": false, "writeTextFile": false},
                    "terminal": false
                },
                "clientInfo": {"name": "relay", "version": env!("CARGO_PKG_VERSION")}
            }),
            Duration::from_secs(30),
        )
        .await
    }
}
