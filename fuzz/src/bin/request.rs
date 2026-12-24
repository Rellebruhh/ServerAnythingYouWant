//! Whatever a visitor sends, the answer never holds a private file. An answer with a
//! part of a file says exactly which part it is.

#![no_main]

use std::{cell::OnceCell, net::SocketAddr, str, time::Duration};

use libfuzzer_sys::fuzz_target;
use sayw_fuzz::{PRIVATE, PUBLIC, Website};
use sayw_runtime::{
    site::{self, SiteFolder},
    visitors::Door,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    runtime::{Builder, Runtime},
    time::timeout,
};

struct Site {
    runtime: Runtime,
    address: SocketAddr,
    _website: Website,
}

impl Site {
    fn new() -> Self {
        let website = Website::new();
        let folder = SiteFolder::open(&website.folder()).unwrap();
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let address = runtime.block_on(async {
            let door = Door::open("127.0.0.1:0".parse().unwrap()).unwrap();
            let address = door.address().unwrap();
            tokio::spawn(site::serve(folder, "my-site".parse().unwrap(), door));
            address
        });
        Self {
            runtime,
            address,
            _website: website,
        }
    }

    /// Sends requests and returns everything that comes back, and whether that was all.
    fn visit(&self, requests: &[u8]) -> (Vec<u8>, bool) {
        self.runtime.block_on(async {
            let mut visitor = TcpStream::connect(self.address).await.unwrap();
            // Otherwise the system would soon run out of ports.
            visitor.set_zero_linger().unwrap();
            // The site may have heard enough before the end.
            visitor.write_all(requests).await.ok();
            let mut answers = Vec::new();
            let end = visitor.read_to_end(&mut answers);
            let end = timeout(Duration::from_millis(200), end).await;
            (answers, matches!(end, Ok(Ok(_))))
        })
    }
}

/// Checks the first answer.
fn check(answer: &[u8]) {
    let end = answer.windows(4).position(|part| part == b"\r\n\r\n");
    let end = end.expect("the answer has no end");
    let head = str::from_utf8(&answer[..end]).expect("the answer isn't text");
    let header = |name: &str| {
        let mut lines = head.lines();
        lines.find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
    };
    let length = header("content-length").map_or(0, |length| length.parse().unwrap());
    let body = &answer[end + 4..][..length];
    match &head[.."HTTP/1.1 200".len()] {
        "HTTP/1.1 200" => {
            let is_whole = PUBLIC.iter().any(|(_, file)| file.as_bytes() == body);
            assert!(is_whole, "this is no public file");
        }
        "HTTP/1.1 206" => {
            let range = header("content-range").unwrap();
            let range = range.strip_prefix("bytes ").unwrap();
            let (part, size) = range.split_once('/').unwrap();
            let (first, last) = part.split_once('-').unwrap();
            let [first, last, size]: [usize; 3] =
                [first, last, size].map(|number| number.parse().unwrap());
            let is_part = PUBLIC.iter().any(|(_, file)| {
                file.len() == size && file.as_bytes().get(first..=last) == Some(body)
            });
            assert!(is_part, "this is another part");
        }
        _ => {}
    }
}

thread_local! {
    static SITE: OnceCell<Site> = const { OnceCell::new() };
}

/// Ends the visit, unless it becomes part of what was sent before.
const GOODBYE: &[u8] = b"\r\n\r\nGET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";

fuzz_target!(|data: &[u8]| {
    let requests = [data, GOODBYE].concat();
    let (answers, is_all) = SITE.with(|site| site.get_or_init(Site::new).visit(&requests));
    let mut parts = answers.windows(PRIVATE.len());
    assert!(
        !parts.any(|part| part == PRIVATE.as_bytes()),
        "a private file"
    );
    // The answer to other requests has no body, even if it says how long that is.
    if is_all && data.starts_with(b"GET ") {
        check(&answers);
    }
});
