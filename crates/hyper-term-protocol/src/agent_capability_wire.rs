use std::io::{Read, Write};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{BrokeredMcpToolExecution, OperationId, OperationState, PermissionDecision, RequestId};

const MAGIC: [u8; 4] = *b"HTAP";
const HEADER_LEN: usize = 12;
pub const AGENT_CAPABILITY_PROTOCOL_VERSION: u16 = 1;
pub const MAX_AGENT_CAPABILITY_FRAME_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum AgentCapabilityRequestId {
    String(String),
    Signed(i64),
    Unsigned(u64),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct AgentCapabilityRequestEnvelope {
    pub request_id: RequestId,
    pub request: AgentCapabilityRequest,
}

/// The complete provider-visible authority vocabulary. The listener supplies
/// task, provider-session, tool-catalog, generation, and expiry scope; none can
/// be selected by the connector.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentCapabilityRequest {
    Hello {
        protocol_version: u16,
    },
    ProposeTool {
        connector_request_id: AgentCapabilityRequestId,
        tool_name: String,
        arguments: serde_json::Value,
        proposal_digest: String,
    },
    RunAuthorizedTool {
        connector_request_id: AgentCapabilityRequestId,
        operation_id: OperationId,
        expected_revision: u64,
        tool_name: String,
        proposal_digest: String,
        arguments: serde_json::Value,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct AgentCapabilityResponseEnvelope {
    pub request_id: Option<RequestId>,
    pub response: AgentCapabilityResponse,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentCapabilityResponse {
    Welcome {
        protocol_version: u16,
        daemon_instance: uuid::Uuid,
    },
    ProposalAccepted {
        connector_request_id: AgentCapabilityRequestId,
        operation_id: OperationId,
        revision: u64,
        state: OperationState,
    },
    ToolExecuted {
        connector_request_id: AgentCapabilityRequestId,
        operation_id: OperationId,
        execution: BrokeredMcpToolExecution,
    },
    Event {
        event: AgentCapabilityEvent,
    },
    Error {
        code: String,
        message: String,
    },
}

/// Only lifecycle facts needed to finish the connector's own pending call are
/// projected. Full task events and Block snapshots never cross this protocol.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentCapabilityEvent {
    PermissionDecided {
        connector_request_id: AgentCapabilityRequestId,
        operation_id: OperationId,
        operation_revision: u64,
        decision: PermissionDecision,
    },
    OperationStateChanged {
        connector_request_id: AgentCapabilityRequestId,
        operation_id: OperationId,
        revision: u64,
        state: OperationState,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum AgentCapabilityFrame {
    Request(AgentCapabilityRequestEnvelope),
    Response(AgentCapabilityResponseEnvelope),
}

#[derive(Serialize)]
#[serde(tag = "direction", content = "payload", rename_all = "snake_case")]
enum AgentCapabilityWire<'a> {
    Request(&'a AgentCapabilityRequestEnvelope),
    Response(&'a AgentCapabilityResponseEnvelope),
}

#[derive(Deserialize)]
#[serde(tag = "direction", content = "payload", rename_all = "snake_case")]
enum OwnedAgentCapabilityWire {
    Request(AgentCapabilityRequestEnvelope),
    Response(AgentCapabilityResponseEnvelope),
}

pub fn write_agent_capability_frame(
    mut writer: impl Write,
    frame: &AgentCapabilityFrame,
) -> Result<(), AgentCapabilityWireError> {
    let payload = match frame {
        AgentCapabilityFrame::Request(request) => {
            serde_json::to_vec(&AgentCapabilityWire::Request(request))?
        }
        AgentCapabilityFrame::Response(response) => {
            serde_json::to_vec(&AgentCapabilityWire::Response(response))?
        }
    };
    if payload.len() > MAX_AGENT_CAPABILITY_FRAME_BYTES {
        return Err(AgentCapabilityWireError::FrameTooLarge {
            actual: payload.len(),
            maximum: MAX_AGENT_CAPABILITY_FRAME_BYTES,
        });
    }
    let mut header = [0_u8; HEADER_LEN];
    header[..4].copy_from_slice(&MAGIC);
    header[4..6].copy_from_slice(&AGENT_CAPABILITY_PROTOCOL_VERSION.to_be_bytes());
    header[6] = 1;
    header[8..12].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    writer.write_all(&header)?;
    writer.write_all(&payload)?;
    writer.flush()?;
    Ok(())
}

pub fn read_agent_capability_frame(
    mut reader: impl Read,
) -> Result<AgentCapabilityFrame, AgentCapabilityWireError> {
    let mut header = [0_u8; HEADER_LEN];
    reader.read_exact(&mut header)?;
    if header[..4] != MAGIC {
        return Err(AgentCapabilityWireError::InvalidMagic);
    }
    let version = u16::from_be_bytes([header[4], header[5]]);
    if version != AGENT_CAPABILITY_PROTOCOL_VERSION {
        return Err(AgentCapabilityWireError::UnsupportedVersion(version));
    }
    if header[6] != 1 {
        return Err(AgentCapabilityWireError::UnknownFrameKind(header[6]));
    }
    let length = u32::from_be_bytes([header[8], header[9], header[10], header[11]]) as usize;
    if length > MAX_AGENT_CAPABILITY_FRAME_BYTES {
        return Err(AgentCapabilityWireError::FrameTooLarge {
            actual: length,
            maximum: MAX_AGENT_CAPABILITY_FRAME_BYTES,
        });
    }
    let mut payload = vec![0_u8; length];
    reader.read_exact(&mut payload)?;
    match serde_json::from_slice::<OwnedAgentCapabilityWire>(&payload)? {
        OwnedAgentCapabilityWire::Request(request) => Ok(AgentCapabilityFrame::Request(request)),
        OwnedAgentCapabilityWire::Response(response) => {
            Ok(AgentCapabilityFrame::Response(response))
        }
    }
}

#[derive(Debug, Error)]
pub enum AgentCapabilityWireError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid Agent capability wire magic")]
    InvalidMagic,
    #[error("unsupported Agent capability protocol version {0}")]
    UnsupportedVersion(u16),
    #[error("unknown Agent capability frame kind {0}")]
    UnknownFrameKind(u8),
    #[error("Agent capability frame length {actual} exceeds maximum {maximum}")]
    FrameTooLarge { actual: usize, maximum: usize },
    #[error("invalid JSON Agent capability frame: {0}")]
    Json(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ControlRequest, ControlRequestEnvelope, WireFrame, write_frame};

    #[test]
    fn narrow_proposal_round_trips_without_task_or_desktop_authority() {
        let original = AgentCapabilityFrame::Request(AgentCapabilityRequestEnvelope {
            request_id: RequestId::new(),
            request: AgentCapabilityRequest::ProposeTool {
                connector_request_id: AgentCapabilityRequestId::Unsigned(7),
                tool_name: "hyper_term.diff.review".into(),
                arguments: serde_json::json!({"before": "a", "after": "b"}),
                proposal_digest: "a".repeat(64),
            },
        });
        let mut bytes = Vec::new();
        write_agent_capability_frame(&mut bytes, &original).unwrap();
        assert_eq!(
            read_agent_capability_frame(bytes.as_slice()).unwrap(),
            original
        );
        let encoded = serde_json::to_value(match &original {
            AgentCapabilityFrame::Request(envelope) => &envelope.request,
            AgentCapabilityFrame::Response(_) => unreachable!(),
        })
        .unwrap();
        assert!(encoded.get("task_id").is_none());
        assert!(encoded.get("decision").is_none());
        assert!(encoded.get("terminal_id").is_none());
    }

    #[test]
    fn desktop_control_frames_are_rejected_by_agent_capability_decoder() {
        let mut bytes = Vec::new();
        write_frame(
            &mut bytes,
            &WireFrame::Request(ControlRequestEnvelope {
                request_id: RequestId::new(),
                request: ControlRequest::CreateTask {
                    title: "forged".into(),
                },
            }),
        )
        .unwrap();
        assert!(matches!(
            read_agent_capability_frame(bytes.as_slice()),
            Err(AgentCapabilityWireError::InvalidMagic)
        ));
    }
}
