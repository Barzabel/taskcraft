//! Newline-delimited JSON over private stdio. Keep the control loop responsive
//! even if the agent stops consuming stdin or leaves a descendant holding stdout.
use super::*;

const MAX_FRAME: u64 = 4 * 1024 * 1024;

pub(super) struct Wire<'a, 'b> {
    process: Process,
    acp: bool,
    outgoing: Option<mpsc::SyncSender<Vec<u8>>>,
    incoming: mpsc::Receiver<Protocol<Value>>,
    limit: &'a mut Limit<'b>,
    sequence: u64,
}

impl<'a, 'b> Wire<'a, 'b> {
    pub fn new(mut process: Process, acp: bool, limit: &'a mut Limit<'b>) -> Self {
        let mut stdin = process.child.stdin.take().unwrap();
        let mut stdout = BufReader::new(process.child.stdout.take().unwrap());
        let mut stderr = process.child.stderr.take().unwrap();
        let (outgoing, writes) = mpsc::sync_channel::<Vec<u8>>(8);
        let (reads, incoming) = mpsc::sync_channel(8);
        std::thread::spawn(move || {
            for frame in writes {
                if stdin.write_all(&frame).and_then(|_| stdin.flush()).is_err() {
                    break;
                }
            }
        });
        // Diagnostics may contain prompts or secrets. Never include them in the task or trace.
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        });
        std::thread::spawn(move || {
            let mut line = Vec::new();
            loop {
                line.clear();
                match stdout
                    .by_ref()
                    .take(MAX_FRAME + 1)
                    .read_until(b'\n', &mut line)
                {
                    Ok(0) => break,
                    Ok(n) if n as u64 <= MAX_FRAME => (),
                    _ => {
                        let _ = reads.send(Err("invalid or oversized client frame"));
                        break;
                    }
                }
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                let frame = serde_json::from_slice::<Value>(&line)
                    .ok()
                    .filter(Value::is_object)
                    .ok_or("expected a JSON object from client");
                if reads.send(frame).is_err() {
                    break;
                }
            }
        });
        Self {
            process,
            acp,
            outgoing: Some(outgoing),
            incoming,
            limit,
            sequence: 0,
        }
    }

    pub fn input(&mut self, prompt: &str) -> Protocol<()> {
        self.outgoing
            .take()
            .ok_or("client stdin already closed")?
            .try_send(prompt.as_bytes().to_vec())
            .map_err(|_| "client stdin closed")
    }

    pub fn send(&self, mut message: Value) -> Protocol<()> {
        if self.acp {
            message["jsonrpc"] = "2.0".into();
        }
        let mut bytes = serde_json::to_vec(&message).map_err(|_| "cannot encode client request")?;
        bytes.push(b'\n');
        self.outgoing
            .as_ref()
            .ok_or("client stdin closed")?
            .try_send(bytes)
            .map_err(|_| "client stdin unavailable")
    }

    pub fn request(&mut self, method: &str, params: Value) -> Protocol<u64> {
        self.sequence += 1;
        self.send(json!({"id":self.sequence,"method":method,"params":params}))?;
        Ok(self.sequence)
    }

    pub fn read(&mut self) -> Protocol<Option<Value>> {
        loop {
            if let Some(reason) = self.limit.stop() {
                return Err(reason);
            }
            match self.incoming.recv_timeout(TICK) {
                Ok(value) => return value.map(Some),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
            }
        }
    }

    pub fn next(&mut self) -> Protocol<Value> {
        let msg = self
            .read()?
            .ok_or("client closed before terminal response")?;
        if self.acp && msg["jsonrpc"] != "2.0" {
            return Err("invalid ACP envelope");
        }
        Ok(msg)
    }

    pub fn reject(&self, message: &Value) -> Protocol<()> {
        self.send(
            json!({"id":message["id"], "error":{"code":-32601,"message":"Unsupported request"}}),
        )
    }

    // Only used for initialization, before a turn can emit evidence.
    pub fn call(&mut self, method: &str, params: Value) -> Protocol<Value> {
        let id = self.request(method, params)?;
        loop {
            let msg = self.next()?;
            if msg.get("method").is_some() {
                if msg.get("id").is_some() {
                    self.reject(&msg)?;
                    return Err("unsupported request during client setup");
                }
            } else if msg["id"] == id {
                return msg
                    .get("result")
                    .filter(|_| msg.get("error").is_none())
                    .cloned()
                    .ok_or("client rejected setup request");
            }
        }
    }

    pub fn wait_success(&mut self) -> Protocol<()> {
        if !self
            .process
            .wait(self.limit)
            .map_err(|_| "client wait failed")??
            .success()
        {
            return Err("client exited unsuccessfully");
        }
        Ok(())
    }

    /// Best effort protocol shutdown, followed by unconditional process tree cleanup.
    pub fn shutdown(&mut self, message: Value, response: Option<u64>) {
        if self.send(message).is_err() {
            return;
        }
        let until = Instant::now() + Duration::from_millis(750);
        while Instant::now() < until {
            if let Ok(Ok(reply)) = self
                .incoming
                .recv_timeout(until.saturating_duration_since(Instant::now()))
            {
                if reply["method"] == "turn/completed"
                    || response.is_some_and(|id| reply["id"] == id && reply.get("method").is_none())
                {
                    break;
                }
            } else {
                break;
            }
        }
    }
}
