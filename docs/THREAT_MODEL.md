# Threat model

This describes what we protect, from whom, and the rule that covers each threat.
Update it in the same pull request as any change that affects it.

**Status** is `planned` until code and a test exist, then `enforced`.

## What we protect

1. The home network: router, cameras, NAS and other devices.
2. The host device: its files, its keys and its ability to keep working.
3. The user's hosted data.
4. Control of the server: who can start, stop, change or publish it.

## Who we defend against

- Anyone on the internet who finds a published server.
- A hosted app that is malicious or has been broken into.
- Another device on the same home network or shared Wi-Fi.
- A web page the user visits that tries to reach the dashboard.
- A relay or tunnel provider that carries the traffic.
- A malicious or vulnerable dependency.

## Threats and rules

| # | Threat | Rule | Status |
|---|---|---|---|
| 1 | A server goes public by accident | Servers start private. Publishing needs a separate confirmation for that one server. | planned |
| 2 | The dashboard is reachable from the internet | The dashboard can't be published and listens only on the device itself. | planned |
| 3 | Outside visitors arrive through a tunnel and look local | A connection from `127.0.0.1` is never proof of identity. Every request needs a login. | planned |
| 4 | A web page sends commands to the dashboard, or uses DNS tricks to reach it | Check the `Host` and `Origin` headers and require a per-session token. | planned |
| 5 | A broken-into app attacks the home network | Hosted apps can't open connections to private address ranges. | planned |
| 6 | A hosted app takes over the host | Rootless containers, no extra privileges, read-only system, no container socket, no host network. | planned |
| 7 | A hosted app uses up memory and freezes the device | The kernel enforces the RAM limit. If it can't, the server doesn't start. | planned |
| 8 | Traffic is read or changed on the way | TLS 1.3 over QUIC between paired devices. Keys are made on the device and never leave it. | planned |
| 9 | A stolen or lost paired device keeps its access | Removing a device blocks it and closes its open connections. | planned |
| 10 | A pairing code is guessed or reused | Codes are random, work once and expire after 5 minutes. | planned |
| 11 | An upload writes or reads outside its folder | Reject absolute paths, `..` and links that lead outside. | planned |
| 12 | Secrets are published with a website | Block `.env`, `.git` and private keys. | planned |
| 13 | Vulnerable or malicious code enters the project | Pull requests only, with vulnerability, licence, source, secret and code scanning. Actions are pinned to exact commits. | enforced |
| 14 | A fake download is passed off as ours | Checksums and GitHub build attestations on every release. | planned |

## Out of scope

- Someone with physical access to an unlocked device, or with administrator rights on it.
- Flaws inside a website or app the user chooses to host. We limit the damage, not the flaw.
- Large denial-of-service attacks on a home connection.

## Known limits

- Relay and tunnel providers can't read the content, but they can see that two
  addresses are communicating, when, and roughly how much.
- Containers share the host's kernel. A kernel flaw could break their isolation.
- Checks catch known problems and common mistakes. They don't prove there are none.
- A pull request can edit the checks that judge it. Read any change to `.github/`,
  `.githooks/`, `deny.toml` or the lint settings line by line before merging it.
