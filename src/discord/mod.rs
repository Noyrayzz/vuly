use std::io::{Read, Write};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const OP_PING: u32 = 3;
const OP_PONG: u32 = 4;

/// Activity type 3 = "Watching" in Discord Rich Presence.
const ACTIVITY_TYPE_WATCHING: u32 = 3;

/// Playback snapshot sent to the background Discord RPC thread.
#[derive(Debug, Clone, PartialEq)]
pub struct PresenceState {
    pub title: String,
    pub subtitle: String,
    pub is_playing: bool,
    pub position_secs: f64,
    pub duration_secs: f64,
}

enum RpcCommand {
    Configure {
        enabled: bool,
        app_id: String,
    },
    Update(Option<PresenceState>),
    Shutdown,
}

/// Non-blocking, opt-in Discord Rich Presence controller.
/// Runs all IPC I/O on a dedicated background thread so playback and UI never block.
pub struct DiscordRpcController {
    tx: Sender<RpcCommand>,
}

impl DiscordRpcController {
    pub fn new(enabled: bool, app_id: String) -> Self {
        let (tx, rx) = mpsc::channel();
        let initial_enabled = enabled;
        let initial_app_id = app_id.trim().to_string();

        if let Err(err) = thread::Builder::new()
            .name("vuly-discord-rpc".into())
            .spawn(move || run_worker(rx, initial_enabled, initial_app_id))
        {
            eprintln!("[vuly][discord] failed to spawn RPC worker: {err}");
        }

        Self { tx }
    }

    pub fn configure(&self, enabled: bool, app_id: String) {
        let _ = self.tx.send(RpcCommand::Configure {
            enabled,
            app_id: app_id.trim().to_string(),
        });
    }

    pub fn update(&self, state: Option<PresenceState>) {
        let _ = self.tx.send(RpcCommand::Update(state));
    }
}

impl Drop for DiscordRpcController {
    fn drop(&mut self) {
        // Send shutdown without blocking the UI thread; even if Discord is unresponsive,
        // process teardown closes the pipe and Discord immediately clears the activity.
        let _ = self.tx.send(RpcCommand::Shutdown);
    }
}

fn run_worker(rx: Receiver<RpcCommand>, mut enabled: bool, mut app_id: String) {
    let mut client: Option<IpcClient> = None;
    let mut last_state: Option<PresenceState> = None;
    let mut last_connect_attempt: Option<Instant> = None;
    let mut nonce_counter: u64 = 1;

    while let Ok(cmd) = rx.recv() {
        match cmd {
            RpcCommand::Shutdown => {
                if let Some(mut c) = client.take() {
                    c.clear_and_close(&mut nonce_counter);
                }
                break;
            }
            RpcCommand::Configure {
                enabled: new_enabled,
                app_id: new_app_id,
            } => {
                let app_changed = app_id != new_app_id;
                enabled = new_enabled;
                app_id = new_app_id;

                if !enabled || app_id.is_empty() || app_changed {
                    if let Some(mut c) = client.take() {
                        c.clear_and_close(&mut nonce_counter);
                    }
                    last_connect_attempt = None;
                }

                if enabled && !app_id.is_empty() {
                    sync_presence(
                        &mut client,
                        &app_id,
                        last_state.as_ref(),
                        &mut last_connect_attempt,
                        &mut nonce_counter,
                    );
                }
            }
            RpcCommand::Update(state) => {
                last_state = state;
                if enabled && !app_id.is_empty() {
                    sync_presence(
                        &mut client,
                        &app_id,
                        last_state.as_ref(),
                        &mut last_connect_attempt,
                        &mut nonce_counter,
                    );
                }
            }
        }
    }
}

fn sync_presence(
    client: &mut Option<IpcClient>,
    app_id: &str,
    state: Option<&PresenceState>,
    last_connect_attempt: &mut Option<Instant>,
    nonce_counter: &mut u64,
) {
    if client.is_none() {
        // Avoid hammering the OS pipe/socket if Discord is not running.
        let retry_ready = last_connect_attempt
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(10));
        if !retry_ready {
            return;
        }
        *last_connect_attempt = Some(Instant::now());
        match IpcClient::connect(app_id) {
            Ok(c) => *client = Some(c),
            Err(_) => return,
        }
    }

    if let Some(c) = client.as_mut() {
        let res = match state {
            Some(presence) => c.set_activity(presence, nonce_counter),
            None => c.clear_activity(nonce_counter),
        };
        if res.is_err() {
            // Connection dropped (Discord closed or restarted); drop and reconnect lazily next time.
            *client = None;
        }
    }
}

fn build_set_activity_payload(
    pid: u32,
    nonce: u64,
    state: Option<&PresenceState>,
    now_unix: u64,
) -> Value {
    let activity = match state {
        Some(p) => {
            let details = truncate_discord_field(&p.title, 128);
            let state_text = if p.is_playing {
                if p.subtitle.trim().is_empty() {
                    "Playing".to_string()
                } else {
                    truncate_discord_field(&p.subtitle, 128)
                }
            } else if p.subtitle.trim().is_empty() {
                "Paused".to_string()
            } else {
                truncate_discord_field(&format!("Paused · {}", p.subtitle), 128)
            };

            let mut obj = json!({
                "type": ACTIVITY_TYPE_WATCHING,
                "details": details,
                "state": state_text,
                "assets": {
                    "large_image": "vuly",
                    "large_text": "Vuly"
                }
            });

            if p.is_playing
                && p.duration_secs.is_finite()
                && p.duration_secs > 1.0
                && p.position_secs.is_finite()
                && p.position_secs >= 0.0
            {
                let pos = p.position_secs.min(p.duration_secs) as u64;
                let dur = p.duration_secs as u64;
                let start = now_unix.saturating_sub(pos);
                let end = start.saturating_add(dur);
                obj["timestamps"] = json!({
                    "start": start,
                    "end": end
                });
            }

            obj
        }
        None => Value::Null,
    };

    json!({
        "cmd": "SET_ACTIVITY",
        "args": {
            "pid": pid,
            "activity": activity
        },
        "nonce": format!("vuly-{nonce}")
    })
}

fn truncate_discord_field(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "Vuly".to_string();
    }
    let char_count = trimmed.chars().count();
    if char_count == 1 {
        // Discord requires activity detail/state strings to be at least 2 characters.
        return format!("{trimmed} ");
    }
    if char_count <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn validate_ipc_response(opcode: u32, body: &[u8]) -> Result<(), String> {
    if opcode == OP_CLOSE {
        return Err("Discord closed IPC connection".to_string());
    }
    if let Ok(val) = serde_json::from_slice::<Value>(body)
        && val.get("evt").and_then(Value::as_str) == Some("ERROR")
    {
        let msg = val
            .get("data")
            .and_then(|d| d.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("unknown RPC error");
        return Err(format!("Discord RPC error: {msg}"));
    }
    Ok(())
}

fn encode_ipc_packet(opcode: u32, payload: &Value) -> Result<Vec<u8>, String> {
    let body = serde_json::to_vec(payload).map_err(|e| format!("serialize error: {e}"))?;
    let len = u32::try_from(body.len()).map_err(|_| "payload too large".to_string())?;
    let mut packet = Vec::with_capacity(8 + body.len());
    packet.extend_from_slice(&opcode.to_le_bytes());
    packet.extend_from_slice(&len.to_le_bytes());
    packet.extend_from_slice(&body);
    Ok(packet)
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(target_os = "windows")]
type PlatformSocket = std::fs::File;

#[cfg(not(target_os = "windows"))]
type PlatformSocket = std::os::unix::net::UnixStream;

struct IpcClient {
    socket: PlatformSocket,
}

impl IpcClient {
    fn connect(app_id: &str) -> Result<Self, String> {
        let socket = open_discord_socket()?;
        let mut client = Self { socket };

        let handshake = json!({
            "v": 1,
            "client_id": app_id
        });
        client.write_packet(OP_HANDSHAKE, &handshake)?;
        client.read_and_validate_response()?;
        Ok(client)
    }

    fn set_activity(&mut self, state: &PresenceState, nonce: &mut u64) -> Result<(), String> {
        *nonce = nonce.wrapping_add(1);
        let payload =
            build_set_activity_payload(std::process::id(), *nonce, Some(state), unix_now_secs());
        self.write_packet(OP_FRAME, &payload)?;
        self.read_and_validate_response()
    }

    fn clear_activity(&mut self, nonce: &mut u64) -> Result<(), String> {
        *nonce = nonce.wrapping_add(1);
        let payload = build_set_activity_payload(std::process::id(), *nonce, None, unix_now_secs());
        self.write_packet(OP_FRAME, &payload)?;
        self.read_and_validate_response()
    }

    /// Fire-and-forget clear + close used on disable/shutdown so unresponsive pipes never hang.
    fn clear_and_close(&mut self, nonce: &mut u64) {
        write_clear_and_close(&mut self.socket, nonce);
    }

    fn read_and_validate_response(&mut self) -> Result<(), String> {
        read_and_validate_stream(&mut self.socket)
    }

    fn write_packet(&mut self, opcode: u32, payload: &Value) -> Result<(), String> {
        write_packet_to(&mut self.socket, opcode, payload)
    }
}

fn write_clear_and_close<W: Write>(writer: &mut W, nonce: &mut u64) {
    *nonce = nonce.wrapping_add(1);
    let payload = build_set_activity_payload(std::process::id(), *nonce, None, unix_now_secs());
    let _ = write_packet_to(writer, OP_FRAME, &payload);
    let _ = write_packet_to(writer, OP_CLOSE, &json!({}));
}

fn read_and_validate_stream<S: Read + Write>(stream: &mut S) -> Result<(), String> {
    for _ in 0..4 {
        let (opcode, body) = read_packet_from(stream)?;
        if opcode == OP_PING {
            let pong: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            write_packet_to(stream, OP_PONG, &pong)?;
            continue;
        }
        return validate_ipc_response(opcode, &body);
    }
    Err("too many consecutive Discord IPC ping frames".to_string())
}

fn write_packet_to<W: Write>(writer: &mut W, opcode: u32, payload: &Value) -> Result<(), String> {
    let bytes = encode_ipc_packet(opcode, payload)?;
    writer
        .write_all(&bytes)
        .map_err(|e| format!("ipc write failed: {e}"))?;
    writer
        .flush()
        .map_err(|e| format!("ipc flush failed: {e}"))
}

fn read_packet_from<R: Read>(reader: &mut R) -> Result<(u32, Vec<u8>), String> {
    let mut header = [0u8; 8];
    reader
        .read_exact(&mut header)
        .map_err(|e| format!("ipc header read failed: {e}"))?;
    let opcode = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if len > 1024 * 1024 {
        return Err("ipc response exceeded size limit".to_string());
    }
    let mut body = vec![0u8; len];
    reader
        .read_exact(&mut body)
        .map_err(|e| format!("ipc body read failed: {e}"))?;
    Ok((opcode, body))
}

#[cfg(target_os = "windows")]
fn open_discord_socket() -> Result<PlatformSocket, String> {
    for i in 0..10 {
        let pipe = format!(r"\\.\pipe\discord-ipc-{i}");
        if let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&pipe)
        {
            return Ok(file);
        }
    }
    Err("Discord IPC pipe not found".to_string())
}

#[cfg(not(target_os = "windows"))]
fn open_discord_socket() -> Result<PlatformSocket, String> {
    use std::path::PathBuf;

    let mut roots: Vec<PathBuf> = Vec::new();
    for key in ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"] {
        if let Ok(val) = std::env::var(key)
            && !val.is_empty()
        {
            let base = PathBuf::from(&val);
            roots.push(base.clone());
            roots.push(base.join("app").join("com.discordapp.Discord"));
            roots.push(base.join("snap.discord"));
        }
    }
    roots.push(PathBuf::from("/tmp"));

    for root in roots {
        for i in 0..10 {
            let candidate = root.join(format!("discord-ipc-{i}"));
            if let Ok(stream) = std::os::unix::net::UnixStream::connect(&candidate) {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                return Ok(stream);
            }
        }
    }
    Err("Discord IPC socket not found".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_little_endian_ipc_packet_header() {
        let payload = json!({"v": 1, "client_id": "123456"});
        let packet = encode_ipc_packet(OP_HANDSHAKE, &payload).unwrap();
        assert_eq!(u32::from_le_bytes(packet[0..4].try_into().unwrap()), 0);
        let len = u32::from_le_bytes(packet[4..8].try_into().unwrap()) as usize;
        assert_eq!(len, packet.len() - 8);
        let decoded: Value = serde_json::from_slice(&packet[8..]).unwrap();
        assert_eq!(decoded["client_id"], "123456");
    }

    #[test]
    fn builds_watching_activity_with_timestamps_when_playing_and_omits_when_paused() {
        let playing = PresenceState {
            title: "World Trigger".into(),
            subtitle: "S01E39 · 1080p".into(),
            is_playing: true,
            position_secs: 600.0,
            duration_secs: 1400.0,
        };
        let p_json = build_set_activity_payload(42, 1, Some(&playing), 1_700_000_600);
        let act = &p_json["args"]["activity"];
        assert_eq!(act["type"], ACTIVITY_TYPE_WATCHING);
        assert_eq!(act["details"], "World Trigger");
        assert_eq!(act["state"], "S01E39 · 1080p");
        assert_eq!(act["timestamps"]["start"], 1_700_000_000);
        assert_eq!(act["timestamps"]["end"], 1_700_001_400);

        let paused = PresenceState {
            is_playing: false,
            ..playing
        };
        let paused_json = build_set_activity_payload(42, 2, Some(&paused), 1_700_000_600);
        assert_eq!(paused_json["args"]["activity"]["state"], "Paused · S01E39 · 1080p");
        assert!(paused_json["args"]["activity"].get("timestamps").is_none());

        let cleared = build_set_activity_payload(42, 3, None, 1_700_000_600);
        assert!(cleared["args"]["activity"].is_null());
    }

    #[test]
    fn validates_ipc_responses_and_truncates_utf8_fields_safely() {
        assert!(validate_ipc_response(OP_FRAME, br#"{"evt":"READY"}"#).is_ok());
        assert!(validate_ipc_response(OP_CLOSE, br#"{"code":4000,"message":"Invalid Client ID"}"#).is_err());
        assert!(
            validate_ipc_response(
                OP_FRAME,
                br#"{"evt":"ERROR","data":{"message":"bad payload"}}"#
            )
            .is_err()
        );

        assert_eq!(truncate_discord_field("", 128), "Vuly");
        assert_eq!(truncate_discord_field("9", 128), "9 ");
        let long_cjk = "あ".repeat(140);
        let truncated = truncate_discord_field(&long_cjk, 128);
        assert_eq!(truncated.chars().count(), 128);
        assert!(truncated.ends_with('…'));
    }

    #[test]
    fn clear_and_close_writes_clear_then_close_without_blocking_read() {
        let mut out = Vec::new();
        let mut nonce = 7;
        write_clear_and_close(&mut out, &mut nonce);
        assert_eq!(nonce, 8);

        let mut cursor = std::io::Cursor::new(out);
        let (op1, body1) = read_packet_from(&mut cursor).unwrap();
        assert_eq!(op1, OP_FRAME);
        let v1: Value = serde_json::from_slice(&body1).unwrap();
        assert!(v1["args"]["activity"].is_null());

        let (op2, _body2) = read_packet_from(&mut cursor).unwrap();
        assert_eq!(op2, OP_CLOSE);
    }

    #[test]
    fn ping_frame_replies_with_pong_before_accepting_ready_frame() {
        struct MockDuplex {
            incoming: std::io::Cursor<Vec<u8>>,
            outgoing: Vec<u8>,
        }
        impl Read for MockDuplex {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.incoming.read(buf)
            }
        }
        impl Write for MockDuplex {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.outgoing.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let mut raw_in = encode_ipc_packet(OP_PING, &json!({"nonce": "ping-1"})).unwrap();
        raw_in.extend_from_slice(&encode_ipc_packet(OP_FRAME, &json!({"evt": "READY"})).unwrap());

        let mut mock = MockDuplex {
            incoming: std::io::Cursor::new(raw_in),
            outgoing: Vec::new(),
        };
        assert!(read_and_validate_stream(&mut mock).is_ok());

        let mut out_cursor = std::io::Cursor::new(mock.outgoing);
        let (pong_op, pong_body) = read_packet_from(&mut out_cursor).unwrap();
        assert_eq!(pong_op, OP_PONG);
        let pong_json: Value = serde_json::from_slice(&pong_body).unwrap();
        assert_eq!(pong_json["nonce"], "ping-1");
    }
}
