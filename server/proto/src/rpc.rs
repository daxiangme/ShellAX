use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_RPC_FRAME_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStateWire {
    Idle,
    Working,
    Blocked,
    Done,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningAgentInfo {
    pub sid: String,
    pub agent_id: String,
    pub title: String,
    pub cwd: String,
    pub state: AgentStateWire,
    pub cols: u16,
    pub rows: u16,
    pub next_offset: u64,
    pub task_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalPush {
    pub approval_id: u64,
    pub principal: String,
    pub host: String,
    pub command: String,
    pub risk: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecisionWire {
    Once,
    Session,
    Deny { reason: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RpcRequest {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RpcResponse {
    pub id: u64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RpcEvent {
    pub event: String,
    pub data: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RpcEnvelope {
    Request(RpcRequest),
    Response(RpcResponse),
    Event(RpcEvent),
}

pub fn encode_rpc_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>> {
    let body = serde_json::to_vec(msg)?;
    ensure!(
        body.len() <= MAX_RPC_FRAME_BYTES,
        "RPC frame exceeds {MAX_RPC_FRAME_BYTES} bytes"
    );
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

pub fn decode_rpc_len(hdr: [u8; 4]) -> Result<usize> {
    let n = u32::from_be_bytes(hdr) as usize;
    ensure!(
        n > 0 && n <= MAX_RPC_FRAME_BYTES,
        "invalid RPC frame length {n}"
    );
    Ok(n)
}
