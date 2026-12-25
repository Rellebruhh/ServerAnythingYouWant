//! What the tests in `fuzz` need to know about messages that are private otherwise.

use serde::{Serialize, de::DeserializeOwned};

use crate::{
    link::{Catalog, Opened, Request},
    message::{self, MessageError},
    pairing::Message,
    qr,
};

/// Finds a pairing code in a picture. Unlike the program, this ends if the library fails.
#[must_use]
pub fn find_code(picture: &[u8], width: usize, height: usize) -> Option<String> {
    qr::search(picture, width, height)
}

/// Reads the message at the start of `stream` as each kind of message in turn, and
/// writes it again. Also says how much of the stream was left.
pub async fn pass_on(stream: &[u8]) -> [Result<(Vec<u8>, usize), MessageError>; 4] {
    [
        pass_on_as::<Message>(stream).await,
        pass_on_as::<Request>(stream).await,
        pass_on_as::<Catalog>(stream).await,
        pass_on_as::<Opened>(stream).await,
    ]
}

async fn pass_on_as<T: Serialize + DeserializeOwned>(
    mut stream: &[u8],
) -> Result<(Vec<u8>, usize), MessageError> {
    let message: T = message::receive(&mut stream).await?;
    let mut written = Vec::new();
    message::send(&mut written, &message).await?;
    Ok((written, stream.len()))
}
