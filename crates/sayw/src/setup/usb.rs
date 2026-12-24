//! Finds boards that are connected over USB.

use std::{fs, io, path::Path};

/// How an Arduino UNO Q shows up once its system has started: the number of its maker, and
/// the number of the product.
const UNO_Q: (&str, &str) = ("2341", "0078");

/// The serial numbers of all boards that Linux lists in this folder, usually
/// `/sys/bus/usb/devices`.
pub fn boards(devices: &Path) -> io::Result<Vec<String>> {
    let mut found = Vec::new();
    for device in fs::read_dir(devices)? {
        let device = device?.path();
        // A part of a device has no numbers of its own.
        let read = |name| fs::read_to_string(device.join(name)).unwrap_or_default();
        let (maker, product, serial) = (read("idVendor"), read("idProduct"), read("serial"));
        let serial = serial.trim();
        if (maker.trim(), product.trim()) == UNO_Q && !serial.is_empty() {
            found.push(serial.to_owned());
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_boards_are_found() {
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(boards(folder.path()).unwrap(), [""; 0]);
        for (name, facts) in [
            // A phone of someone else's, and the socket that everything is plugged in to.
            (
                "1-1",
                &[
                    ("idVendor", "18d1"),
                    ("idProduct", "4ee7"),
                    ("serial", "PHONE"),
                ][..],
            ),
            ("usb1", &[("idVendor", "1d6b"), ("idProduct", "0002")]),
            // Another board of the same maker.
            (
                "1-2",
                &[
                    ("idVendor", "2341"),
                    ("idProduct", "0043"),
                    ("serial", "UNO"),
                ],
            ),
            (
                "1-3",
                &[
                    ("idVendor", "2341"),
                    ("idProduct", "0078"),
                    ("serial", "UNOQ"),
                ],
            ),
            ("1-3:1.0", &[("bInterfaceClass", "ff")]),
            ("1-4", &[("idVendor", "2341"), ("idProduct", "0078")]),
        ] {
            let device = folder.path().join(name);
            fs::create_dir(&device).unwrap();
            for (name, value) in facts {
                fs::write(device.join(name), format!("{value}\n")).unwrap();
            }
        }
        assert_eq!(boards(folder.path()).unwrap(), ["UNOQ"]);
        assert!(boards(&folder.path().join("nowhere")).is_err());
    }
}
