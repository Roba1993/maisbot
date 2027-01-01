//! Length-framed messages over the hub's local socket.
use anyhow::Result;
use bytes::Bytes;
use futures_util::{
    SinkExt, StreamExt,
    stream::{SplitSink, SplitStream},
};
use serde::{Serialize, de::DeserializeOwned};
use tokio::net::UnixStream;
use tokio_util::codec::{Framed, LengthDelimitedCodec};

use crate::{MAX_FRAME, decode, encode};

pub struct Local(Framed<UnixStream, LengthDelimitedCodec>);

pub struct LocalSender(SplitSink<Framed<UnixStream, LengthDelimitedCodec>, Bytes>);
pub struct LocalReceiver(SplitStream<Framed<UnixStream, LengthDelimitedCodec>>);

impl Local {
    pub fn new(stream: UnixStream) -> Self {
        Self(LengthDelimitedCodec::builder().max_frame_length(MAX_FRAME).new_framed(stream))
    }

    pub fn split(self) -> (LocalSender, LocalReceiver) {
        let (tx, rx) = self.0.split();
        (LocalSender(tx), LocalReceiver(rx))
    }
}

impl LocalSender {
    pub async fn send<T: Serialize>(&mut self, message: &T) -> Result<()> {
        Ok(self.0.send(encode(message).into()).await?)
    }
}

impl LocalReceiver {
    /// The next message, or `None` once the other side closed the connection.
    pub async fn next<T: DeserializeOwned>(&mut self) -> Result<Option<T>> {
        match self.0.next().await {
            Some(frame) => Ok(Some(decode(&frame?)?)),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_bytes::ByteBuf;

    use super::*;
    use crate::ExecOutput;

    #[tokio::test]
    async fn local_messages_round_trip() {
        let (a, b) = UnixStream::pair().unwrap();
        let (mut tx, _keep) = Local::new(a).split();
        let (_tx, mut rx) = Local::new(b).split();
        let data = vec![0, 255, 10, 13];
        tx.send(&ExecOutput::Stdout(ByteBuf::from(data.clone()))).await.unwrap();
        tx.send(&ExecOutput::Exit(3)).await.unwrap();
        assert!(matches!(rx.next().await.unwrap(), Some(ExecOutput::Stdout(d)) if d == data));
        assert!(matches!(rx.next().await.unwrap(), Some(ExecOutput::Exit(3))));
    }
}
