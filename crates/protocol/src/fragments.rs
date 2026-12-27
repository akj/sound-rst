//! How a message crosses a slow link without looking like a dead one.
//!
//! Each end gives a connection up when it hears nothing for a while, and a
//! WebSocket frame is heard only once all of it has come. So a large
//! message, as a map with its own sounds, goes in many frames with a ping
//! after each. The end that reads it hears the pings between the frames,
//! and the end that sends it hears their answers, which also prove how far
//! the message has come. An end that knows nothing of this puts the
//! frames together and answers the pings all the same, as every WebSocket
//! does.

use std::collections::VecDeque;

use tungstenite::protocol::frame::Frame;
use tungstenite::protocol::frame::coding::{Data, OpCode};
use tungstenite::{Bytes, Message};

/// The most bytes of a message in one frame. A link that carries fewer
/// within an end's silence limit is as good as dead to it.
const FRAGMENT_BYTES: usize = 16 * 1024;

/// The frames that carry `message`, in order, with a ping between each and
/// the next; only `message` itself if it fits in one.
pub fn fragments(message: Message) -> VecDeque<Message> {
    let (mut kind, mut rest) = match message {
        Message::Text(text) if text.len() > FRAGMENT_BYTES => (Data::Text, Bytes::from(text)),
        Message::Binary(bytes) if bytes.len() > FRAGMENT_BYTES => (Data::Binary, bytes),
        whole => return VecDeque::from([whole]),
    };
    let mut frames = VecDeque::new();
    while rest.len() > FRAGMENT_BYTES {
        let part = rest.split_to(FRAGMENT_BYTES);
        frames.push_back(Message::Frame(Frame::message(
            part,
            OpCode::Data(kind),
            false,
        )));
        frames.push_back(Message::Ping(Bytes::new()));
        kind = Data::Continue;
    }
    frames.push_back(Message::Frame(Frame::message(
        rest,
        OpCode::Data(kind),
        true,
    )));
    frames
}
