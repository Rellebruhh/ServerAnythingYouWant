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
| 2 | The dashboard is reachable from the internet | It listens only on the device itself and closes when nobody uses it. Only servers can be published, never the dashboard. | enforced |
| 3 | Outside visitors arrive through a tunnel and look local | A connection from `127.0.0.1` is never proof of identity. Every request needs a login, from a link that works once. | enforced |
| 4 | A web page sends commands to the dashboard, or uses DNS tricks to reach it | It answers only to its own address and its own page. The login isn't a cookie, so browsers never send it along by themselves. | enforced |
| 5 | A broken-into app attacks the home network | A firewall in the app's own network blocks every private address range and all of IPv6. The app starts only after the kernel confirms the rules, and has no right to change them. | enforced |
| 6 | A hosted app takes over the host | Rootless containers in a user range of their own, no privileges, read-only system, no container socket, no host network. | enforced |
| 7 | A hosted server uses up memory and freezes the device | The kernel enforces the RAM limit, without swap. If it can't, the server doesn't start. | enforced |
| 8 | Traffic is read or changed on the way | TLS 1.3 over QUIC between paired devices. Keys are made on the device and never leave it. | planned |
| 9 | A stolen or lost paired device keeps its access | Removing a device blocks it and closes its open connections. | planned |
| 10 | A pairing code is guessed or reused | Codes are random, work once and expire after 5 minutes. | planned |
| 11 | A website request or link reads files outside the website's folder | The kernel refuses to leave the folder or follow any link inside it. Home and system folders can't be chosen. | enforced |
| 12 | Secrets are published with a website | Never send hidden files such as `.env` and `.git`, or private keys. `.well-known` is the one exception. | enforced |
| 13 | Vulnerable or malicious code enters the project | Pull requests only, with vulnerability, licence, source, secret and code scanning. Actions are pinned to exact commits. | enforced |
| 14 | A fake download is passed off as ours | Checksums and GitHub build attestations on every release. | planned |
| 15 | A web page the user visits reads a private website, by pointing its own domain at this device | A website answers only to its own address. | enforced |
| 16 | A broken-into website server attacks the home network | Once it is listening, it permanently gives up the right to open connections, send messages or run programs. It can only answer visitors. | enforced |
| 17 | An app changes without the user knowing | It always runs the exact image that was downloaded. Nothing is downloaded when it starts. | enforced |
| 18 | Another person with an account on the same device uses the dashboard | The kernel says whose program is at the other end. Everyone else is disconnected at once. | enforced |
| 19 | A hosted app receives the login of another app, or of the dashboard | Browsers send the cookies of `127.0.0.1` to every port, so each server has an address of its own, such as `my-site.localhost`. The dashboard uses no cookies. | enforced |

## Out of scope

- Someone with physical access to an unlocked device, or with administrator rights on it.
- Flaws inside a website or app the user chooses to host. We limit the damage, not the flaw.
- Large denial-of-service attacks on a home connection.

## Known limits

- Relay and tunnel providers can't read the content, but they can see that two
  addresses are communicating, when, and roughly how much.
- Secret files are recognised by name. A password inside `notes.txt` would still be
  published.
- The website server runs as the user who started it. A flaw in it could expose other
  files that user can read, although it couldn't send them anywhere by itself.
- A program that runs as the same user can do whatever that user can, including use
  the dashboard.
- Servers answer over IPv4 only. Another person with an account on the same device
  could wait at the same port over IPv6, which some browsers try first.
- Website connections have no time limit or maximum number yet. That must be added
  before a website can be opened from outside the device.
- An app might reach the router through the home's public address, if the router
  answers there. We don't know that address, so we can't block it.
- The block covers the networks this device is attached to when the app starts.
  Private address ranges are always covered. A new network with public addresses is
  covered from the next start.
- An app can look up names, which may include names of devices at home.
- An image is trusted as its publisher made it. We check that the download is
  encrypted and complete, not that the app is honest.
- Containers share the host's kernel. A kernel flaw could break their isolation.
- Checks catch known problems and common mistakes. They don't prove there are none.
- A pull request can edit the checks that judge it. Read any change to `.github/`,
  `.githooks/`, `deny.toml` or the lint settings line by line before merging it.
