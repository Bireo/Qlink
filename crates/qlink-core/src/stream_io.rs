//! Length-prefixed Protobuf framing over QUIC bidirectional streams.

use anyhow::{anyhow, Result};
use prost::Message;
use qlink_proto::control::{frame_encode, ControlMessage};
use quinn::{RecvStream, SendStream};

const MAX_CONTROL_FRAME: usize = 4 * 1024 * 1024;

pub async fn write_control(send: &mut SendStream, msg: &ControlMessage) -> Result<()> {
    let encoded = frame_encode(msg);
    send.write_all(&encoded).await?;
    Ok(())
}

pub async fn read_control(recv: &mut RecvStream) -> Result<Option<ControlMessage>> {
    let mut len_buf = [0u8; 4];
    match recv.read_exact(&mut len_buf).await {
        Ok(()) => {}
        Err(quinn::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(anyhow!("read control frame len: {e}")),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_CONTROL_FRAME {
        return Err(anyhow!("control frame exceeds limit: {len}"));
    }
    let mut body = vec![0u8; len];
    recv.read_exact(&mut body).await?;
    let msg = ControlMessage::decode(body.as_slice())?;
    Ok(Some(msg))
}
