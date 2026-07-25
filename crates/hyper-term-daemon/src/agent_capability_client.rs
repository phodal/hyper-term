use std::collections::VecDeque;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, bounded};
use hyper_term_protocol::{
    AGENT_CAPABILITY_PROTOCOL_VERSION, AgentCapabilityFrame, AgentCapabilityRequest,
    AgentCapabilityRequestEnvelope, AgentCapabilityResponse, AgentCapabilityWireError, RequestId,
    read_agent_capability_frame, write_agent_capability_frame,
};
use thiserror::Error;

const CLIENT_FRAME_CAPACITY: usize = 256;
const CLIENT_PENDING_CAPACITY: usize = 256;

/// Blocking client for the provider-visible, proposal-only Agent capability
/// plane. Its type cannot construct or encode desktop control requests.
pub struct AgentCapabilityClient {
    writer: UnixStream,
    frames: Receiver<Result<AgentCapabilityFrame, AgentCapabilityWireError>>,
    pending: VecDeque<AgentCapabilityFrame>,
    reader: Option<JoinHandle<()>>,
}

impl AgentCapabilityClient {
    pub fn connect(
        path: impl AsRef<Path>,
        timeout: Duration,
    ) -> Result<Self, AgentCapabilityClientError> {
        if timeout.is_zero() {
            return Err(AgentCapabilityClientError::InvalidTimeout);
        }
        let mut stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        let hello_id = RequestId::new();
        write_agent_capability_frame(
            &mut stream,
            &AgentCapabilityFrame::Request(AgentCapabilityRequestEnvelope {
                request_id: hello_id,
                request: AgentCapabilityRequest::Hello {
                    protocol_version: AGENT_CAPABILITY_PROTOCOL_VERSION,
                },
            }),
        )?;
        match read_agent_capability_frame(&mut stream)? {
            AgentCapabilityFrame::Response(response)
                if response.request_id == Some(hello_id)
                    && matches!(
                        response.response,
                        AgentCapabilityResponse::Welcome {
                            protocol_version: AGENT_CAPABILITY_PROTOCOL_VERSION,
                            ..
                        }
                    ) => {}
            AgentCapabilityFrame::Response(response) => {
                return Err(AgentCapabilityClientError::HandshakeRejected(Box::new(
                    response.response,
                )));
            }
            frame => {
                return Err(AgentCapabilityClientError::UnexpectedHandshake(Box::new(
                    frame,
                )));
            }
        }
        stream.set_read_timeout(None)?;
        stream.set_write_timeout(None)?;
        let mut reader_stream = stream.try_clone()?;
        let (sender, frames) = bounded(CLIENT_FRAME_CAPACITY);
        let reader = thread::Builder::new()
            .name("hyperd-agent-capability-reader".into())
            .spawn(move || {
                loop {
                    let frame = read_agent_capability_frame(&mut reader_stream);
                    let terminal = frame.is_err();
                    if sender.send(frame).is_err() || terminal {
                        break;
                    }
                }
            })?;
        Ok(Self {
            writer: stream,
            frames,
            pending: VecDeque::new(),
            reader: Some(reader),
        })
    }

    pub fn request(
        &mut self,
        request: AgentCapabilityRequest,
        timeout: Duration,
    ) -> Result<AgentCapabilityResponse, AgentCapabilityClientError> {
        if timeout.is_zero() {
            return Err(AgentCapabilityClientError::InvalidTimeout);
        }
        let request_id = RequestId::new();
        write_agent_capability_frame(
            &mut self.writer,
            &AgentCapabilityFrame::Request(AgentCapabilityRequestEnvelope {
                request_id,
                request,
            }),
        )?;
        let deadline = Instant::now() + timeout;
        let mut deferred = std::mem::take(&mut self.pending);
        let result = self.wait_for_response(request_id, deadline, &mut deferred);
        self.pending = deferred;
        result
    }

    fn wait_for_response(
        &self,
        request_id: RequestId,
        deadline: Instant,
        deferred: &mut VecDeque<AgentCapabilityFrame>,
    ) -> Result<AgentCapabilityResponse, AgentCapabilityClientError> {
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(AgentCapabilityClientError::Timeout);
            }
            match self.receive_frame(remaining)? {
                AgentCapabilityFrame::Response(response)
                    if response.request_id == Some(request_id) =>
                {
                    return Ok(response.response);
                }
                frame => push_pending(deferred, frame)?,
            }
        }
    }

    pub fn recv_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<AgentCapabilityFrame, AgentCapabilityClientError> {
        if timeout.is_zero() {
            return Err(AgentCapabilityClientError::InvalidTimeout);
        }
        if let Some(frame) = self.pending.pop_front() {
            return Ok(frame);
        }
        self.receive_frame(timeout)
    }

    fn receive_frame(
        &self,
        timeout: Duration,
    ) -> Result<AgentCapabilityFrame, AgentCapabilityClientError> {
        match self.frames.recv_timeout(timeout) {
            Ok(Ok(frame)) => Ok(frame),
            Ok(Err(error)) => Err(error.into()),
            Err(RecvTimeoutError::Timeout) => Err(AgentCapabilityClientError::Timeout),
            Err(RecvTimeoutError::Disconnected) => Err(AgentCapabilityClientError::Disconnected),
        }
    }
}

fn push_pending(
    pending: &mut VecDeque<AgentCapabilityFrame>,
    frame: AgentCapabilityFrame,
) -> Result<(), AgentCapabilityClientError> {
    if pending.len() == CLIENT_PENDING_CAPACITY {
        return Err(AgentCapabilityClientError::PendingOverflow);
    }
    pending.push_back(frame);
    Ok(())
}

impl Drop for AgentCapabilityClient {
    fn drop(&mut self) {
        let _ = self.writer.shutdown(Shutdown::Both);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

#[derive(Debug, Error)]
pub enum AgentCapabilityClientError {
    #[error("Agent capability client I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("Agent capability frame failed: {0}")]
    Wire(#[from] AgentCapabilityWireError),
    #[error("daemon rejected the Agent capability handshake: {0:?}")]
    HandshakeRejected(Box<AgentCapabilityResponse>),
    #[error("daemon sent an unexpected Agent capability handshake frame: {0:?}")]
    UnexpectedHandshake(Box<AgentCapabilityFrame>),
    #[error("Agent capability request timed out")]
    Timeout,
    #[error("Agent capability stream disconnected")]
    Disconnected,
    #[error("Agent capability pending queue exceeded its bound")]
    PendingOverflow,
    #[error("Agent capability timeout must be positive")]
    InvalidTimeout,
}
