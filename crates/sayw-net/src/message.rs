//! Short messages between devices: a length, then JSON.

use std::{
    fmt,
    io::{self, Read, Write},
};

use serde::{Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The longest message that is sent or accepted.
pub const MAX_BYTES: u16 = 32 * 1024;

/// Why a message couldn't be sent or understood.
#[derive(Debug)]
pub enum MessageError {
    /// The connection ended or failed.
    Connection(io::Error),
    /// It is longer than allowed.
    TooLong,
    /// It isn't a message that this version understands.
    NotUnderstood(serde_json::Error),
}

impl fmt::Display for MessageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connection(error) => write!(f, "the connection failed: {error}"),
            Self::TooLong => f.write_str("a message was too long"),
            Self::NotUnderstood(_) => {
                f.write_str("the other device sent something this version doesn't understand")
            }
        }
    }
}

impl std::error::Error for MessageError {}

/// Sends one message.
///
/// # Errors
///
/// Returns an error if the message is too long or the connection fails.
pub async fn send<T: Serialize>(
    stream: &mut (impl AsyncWrite + Unpin),
    message: &T,
) -> Result<(), MessageError> {
    let written = stream.write_all(&encode(message)?).await;
    written.map_err(MessageError::Connection)
}

/// The same for a program that waits.
///
/// # Errors
///
/// See [`send`].
pub fn write<T: Serialize>(stream: &mut impl Write, message: &T) -> Result<(), MessageError> {
    let written = stream.write_all(&encode(message)?);
    written.map_err(MessageError::Connection)
}

fn encode(message: &impl Serialize) -> Result<Vec<u8>, MessageError> {
    let text = serde_json::to_vec(message).map_err(MessageError::NotUnderstood)?;
    let length = u16::try_from(text.len())
        .ok()
        .filter(|length| *length <= MAX_BYTES)
        .ok_or(MessageError::TooLong)?;
    Ok([&length.to_be_bytes()[..], &text].concat())
}

/// Receives one message, and reads nothing after it.
///
/// # Errors
///
/// Returns an error if the message is too long, isn't understood or doesn't arrive
/// in full.
pub async fn receive<T: DeserializeOwned>(
    stream: &mut (impl AsyncRead + Unpin),
) -> Result<T, MessageError> {
    let length = stream.read_u16().await.map_err(MessageError::Connection)?;
    let mut text = room_for(length)?;
    let read = stream.read_exact(&mut text).await;
    read.map_err(MessageError::Connection)?;
    serde_json::from_slice(&text).map_err(MessageError::NotUnderstood)
}

/// The same for a program that waits.
///
/// # Errors
///
/// See [`receive`].
pub fn read<T: DeserializeOwned>(stream: &mut impl Read) -> Result<T, MessageError> {
    let mut length = [0; 2];
    let read = stream.read_exact(&mut length);
    read.map_err(MessageError::Connection)?;
    let mut text = room_for(u16::from_be_bytes(length))?;
    let read = stream.read_exact(&mut text);
    read.map_err(MessageError::Connection)?;
    serde_json::from_slice(&text).map_err(MessageError::NotUnderstood)
}

fn room_for(length: u16) -> Result<Vec<u8>, MessageError> {
    if length > MAX_BYTES {
        return Err(MessageError::TooLong);
    }
    Ok(vec![0; usize::from(length)])
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    enum Example {
        Hello { name: String },
        Bye,
    }

    async fn sent(message: &impl Serialize) -> Result<Vec<u8>, MessageError> {
        let mut bytes = Vec::new();
        send(&mut bytes, message).await.map(|()| bytes)
    }

    #[tokio::test]
    async fn messages_arrive_as_sent_and_leave_the_rest_alone() {
        let hello = Example::Hello { name: "é".into() };
        let mut bytes = sent(&hello).await.unwrap();
        bytes.extend(sent(&Example::Bye).await.unwrap());
        bytes.extend(b"raw data");

        let mut stream = &bytes[..];
        assert_eq!(receive::<Example>(&mut stream).await.unwrap(), hello);
        assert_eq!(receive::<Example>(&mut stream).await.unwrap(), Example::Bye);
        assert_eq!(stream, b"raw data");

        // The same for a program that waits.
        let mut stream = &bytes[..];
        assert_eq!(read::<Example>(&mut stream).unwrap(), hello);
        assert_eq!(read::<Example>(&mut stream).unwrap(), Example::Bye);
        assert_eq!(stream, b"raw data");
        let mut written = Vec::new();
        write(&mut written, &hello).unwrap();
        write(&mut written, &Example::Bye).unwrap();
        assert!(bytes.starts_with(&written) && !written.is_empty());
    }

    #[tokio::test]
    async fn long_messages_are_refused_on_both_sides() {
        let longest = usize::from(MAX_BYTES) - 2; // Two quotes.
        assert!(sent(&"x".repeat(longest)).await.is_ok());
        let error = sent(&"x".repeat(longest + 1)).await.unwrap_err();
        assert!(matches!(error, MessageError::TooLong));

        // Refused by its length alone, before anything else is read.
        let bytes = (MAX_BYTES + 1).to_be_bytes();
        let error = receive::<String>(&mut &bytes[..]).await.unwrap_err();
        assert!(matches!(error, MessageError::TooLong), "{error}");
        let error = read::<String>(&mut &bytes[..]).unwrap_err();
        assert!(matches!(error, MessageError::TooLong), "{error}");
        let error = write(&mut Vec::new(), &"x".repeat(longest + 1)).unwrap_err();
        assert!(matches!(error, MessageError::TooLong), "{error}");
    }

    #[tokio::test]
    async fn broken_messages_are_an_error() {
        let whole = sent(&Example::Hello { name: "a".into() }).await.unwrap();
        for end in 0..whole.len() {
            let error = receive::<Example>(&mut &whole[..end]).await.unwrap_err();
            assert!(
                matches!(error, MessageError::Connection(_)),
                "{end}: {error}"
            );
            let error = read::<Example>(&mut &whole[..end]).unwrap_err();
            assert!(
                matches!(error, MessageError::Connection(_)),
                "{end}: {error}"
            );
        }
        for text in [
            "",
            "{",
            "nonsense",
            "\"Later\"",
            "{\"Hello\":{}}",
            "\"Bye\" 1",
            "\u{0}",
        ] {
            let mut bytes = u16::try_from(text.len()).unwrap().to_be_bytes().to_vec();
            bytes.extend(text.as_bytes());
            let error = receive::<Example>(&mut &bytes[..]).await.unwrap_err();
            assert!(
                matches!(error, MessageError::NotUnderstood(_)),
                "{text}: {error}"
            );
        }
    }
}
