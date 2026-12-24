//! Wireless networks near a board, as `NetworkManager` lists them.

/// A network that the board could use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Network {
    /// What it calls itself. Anyone nearby can choose that freely.
    pub name: String,
    /// How a password protects it, or `None` if it needs none.
    pub protection: Option<&'static str>,
}

/// Reads a list with the signal, the protection and the name of a network on each line. The
/// strongest one comes first. Leaves out those that need more than a password.
pub fn networks(list: &str) -> Vec<Network> {
    let mut found: Vec<(u8, Network)> = list.lines().filter_map(network).collect();
    found.sort_by_key(|(signal, _)| std::cmp::Reverse(*signal));
    let mut networks: Vec<Network> = Vec::new();
    for (_, network) in found {
        // Several stations can belong to the same network.
        if networks.iter().all(|known| known.name != network.name) {
            networks.push(network);
        }
    }
    networks
}

fn network(line: &str) -> Option<(u8, Network)> {
    let [signal, security, name] = fields(line).try_into().ok()?;
    let protection = match security.as_str() {
        "" | "--" => None,
        // Whoever signs in there also needs a name, or a certificate.
        security if security.contains("802.1X") => return None,
        "WPA3" => Some("sae"),
        security if security.contains("WPA") => Some("wpa-psk"),
        _ => return None,
    };
    if name.is_empty() {
        return None;
    }
    Some((signal.parse().ok()?, Network { name, protection }))
}

/// The parts between colons. A backslash comes before each colon and backslash that belongs
/// to a part.
fn fields(line: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut letters = line.chars();
    while let Some(letter) = letters.next() {
        let letter = match letter {
            ':' => {
                fields.push(String::new());
                continue;
            }
            '\\' => letters.next(),
            letter => Some(letter),
        };
        if let Some(field) = fields.last_mut() {
            field.extend(letter);
        }
    }
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_shows_every_usable_network_once() {
        let network = |name: &str, protection| Network {
            name: name.to_owned(),
            protection,
        };
        let list = "\
41:WPA2:Home
12:WPA3:Newest
87:WPA1 WPA2:Home
70::Guests
64:WPA2 WPA3:Caf\u{e9}\\: up\\\\stairs
90:WPA2 802.1X:Office
95:WEP:Ancient
99:WPA2:
x:WPA2:No signal
50:WPA2
";
        let expected = [
            network("Home", Some("wpa-psk")),
            network("Guests", None),
            network("Caf\u{e9}: up\\stairs", Some("wpa-psk")),
            network("Newest", Some("sae")),
        ];
        assert_eq!(networks(list), expected);
        assert_eq!(networks(""), []);
    }
}
