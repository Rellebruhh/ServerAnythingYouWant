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
- A paired device that is stolen or has been broken into.
- A web page the user visits that tries to reach the dashboard.
- Someone who sees a pairing code, or can change it on its way to the other device.
- Whoever carries or watches the traffic between devices.
- A malicious or vulnerable dependency.

## Threats and rules

| # | Threat | Rule | Status |
|---|---|---|---|
| 1 | A server goes public by accident | Servers start private. To publish one, the user has to type its name. Whoever cancels at any time, or closes the terminal, still has a private server. That includes a server on another device, even if the connection breaks off at the very end. | enforced |
| 2 | The dashboard is reachable from the internet | It listens only on the device itself and closes when nobody uses it. Only servers can be published, never the dashboard. | enforced |
| 3 | Outside visitors arrive through a tunnel and look local | A connection from `127.0.0.1` is never proof of identity. Every request needs a login, from a link that works once. | enforced |
| 4 | A web page sends commands to the dashboard, or uses DNS tricks to reach it | It answers only to its own address and its own page. The browser says which page a request comes from in a way that neither pages nor extensions that change origins affect. The login isn't a cookie, so browsers never send it along by themselves. | enforced |
| 5 | A broken-into app attacks the home network | A firewall in the app's own network blocks every private address range, every network that the device is in, and all of IPv6. The app starts only after the kernel confirms the rules, and has no right to change them. If the device joins a network that can't be blocked, the app stops. | enforced |
| 6 | A hosted app takes over the host | Rootless containers, each with user numbers of its own, no privileges, read-only system, no container socket, no host network. | enforced |
| 7 | A hosted server uses up memory, and freezes the device or ends the user's session | The kernel enforces the RAM limit, without swap. If it can't, the server doesn't start. systemd starts nothing else in the group of a server, because the kernel could end it together with the server, and with it the whole session. | enforced |
| 8 | Traffic is read or changed on the way | TLS 1.3 over QUIC between paired devices, with a key exchange that is also designed to hold against quantum computers. Keys are made on the device and never leave it. | enforced |
| 9 | A stolen or lost paired device keeps its access | Removing a device blocks it and closes its open connections. If the list of paired devices is damaged, nobody gets in. | enforced |
| 10 | A pairing code is guessed or reused | Codes are random, work once and expire after 5 minutes. | enforced |
| 11 | A website request or link reads files outside the website's folder | The kernel refuses to leave the folder or follow any link inside it. Home and system folders can't be chosen. | enforced |
| 12 | Secrets are published with a website | Never send hidden files such as `.env` and `.git`, or private keys. `.well-known` is the one exception. | enforced |
| 13 | Vulnerable or malicious code enters the project | Pull requests only, with vulnerability, licence, source, secret and code scanning. Actions are pinned to exact commits. | enforced |
| 14 | A fake download is passed off as ours | Checksums and GitHub build attestations on every release. | planned |
| 15 | A web page the user visits reads a private website, by pointing its own domain at this device | A website answers only to its own address. | enforced |
| 16 | A broken-into website server attacks the home network | Once it is listening, it permanently gives up the right to open connections, send messages, run programs or get into other programs of the user. It can only answer visitors. | enforced |
| 17 | An app changes without the user knowing | It always runs the exact image that was downloaded. Nothing is downloaded when it starts. | enforced |
| 18 | Another person with an account on the same device uses the dashboard, or the servers of paired devices | The kernel says whose program is at the other end. Everyone else is disconnected at once. | enforced |
| 19 | A hosted app receives the login of another app, or of the dashboard | Browsers send the cookies of `127.0.0.1` to every port, so each server has an address of its own, such as `my-site.localhost`. The dashboard uses no cookies. | enforced |
| 20 | Someone else uses a pairing code, or swaps it for one of theirs on its way | The user copies a number from one device to the other, and then agrees on both. The number depends on both keys and on something random from each device. So nobody in between can make both show the same one. | enforced |
| 21 | A paired device reaches more than the servers | It can ask for a server by name, and for nothing else on the device, unless the user allows it more (row 28). | enforced |
| 22 | The program that connects paired devices is broken into | Once it has started, the kernel lets it read only what it needs, change only its own notes and run nothing. Its RAM is limited as well. | enforced |
| 23 | Visitors use up a website, by opening many connections and then neither asking nor reading | It has room for 256 connections and keeps little for each. Whoever neither asks nor takes anything for 30 seconds has to leave. | enforced |
| 24 | The Tailscale of a public server is broken into | Each public server has one of its own, in a container like those of apps (rows 5 to 7). It reaches the internet and the port of that server, and nothing else on the device or at home. | enforced |
| 25 | A server stays public against the user's will, or another program takes its place | Making it private ends its link at once, and it stays private after a restart even if the command is closed halfway. When a server stops, its link ends first, so its port never leads to another program. If the server crashes, its link ends within seconds. | enforced |
| 26 | Someone answers in the name of a public server that no longer exists | Removing a server deletes the key of its link. | enforced |
| 27 | A changed copy of Tailscale is downloaded | The program names its exact contents, and Podman refuses anything else. | enforced |
| 28 | A paired device manages this one against the user's will | Pairing doesn't include that. The user has to allow it on this device, for each device by itself, or set this device up from the other one (row 32). The right is checked for every order, and taking it back closes the connections of that device at once. | enforced |
| 29 | A device that may manage this one does more than run servers | It can give a fixed set of orders: check the device, and list, run, update, start, stop, remove and publish servers. They go through the same checks and limits as the user's own. None of them reads a file of this device, pairs a device or gives anyone a right. | enforced |
| 30 | A website that another device sends ends up outside its folder, or fills the disk | The kernel refuses to leave the folder or follow links, and nothing is accepted that visitors never see (row 12). The size is agreed on first, and 1 GB of storage stays free. What doesn't arrive in full is deleted. | enforced |
| 31 | Removing a server deletes files that exist nowhere else | A website's own folder is never deleted. A copy that another device has sent is, and so are the files that an app has kept, but only after the user has typed the name of the server. | enforced |
| 32 | Someone sets up a board that isn't theirs, or pretends to be the user's board | The setup only uses a way in that the user already has: a cable, or SSH, which knows the key of the board. Both devices introduce themselves over that connection. It is the only time that no number has to be compared (row 20). | enforced |
| 33 | The password of a board or of the wireless network gets out | The user's terminal doesn't show it. It reaches the board only through the cable or an encrypted connection, never as part of a command, which others on either device could see. Nothing keeps it but the board's own settings. | enforced |
| 34 | Someone else with an account on the user's device listens to the setup of a board, or uses the board | The tool for USB works through a helper, which usually anyone on the device can reach or pretend to be. The setup starts one that only the user can reach, and that ends with it. It uses one that is already running only if the kernel says that it belongs to the user. | enforced |
| 35 | A board is left open after the setup | An account without a password gets one before anything is installed. No new way in is opened on the board. | enforced |
| 36 | Something on the board fools the user's terminal | Whatever the board says loses the characters that control a terminal, and so do the names of wireless networks. If it asks the user to sign in, that leads to Tailscale and nowhere else. | enforced |
| 37 | An app gets the files of another app | The files that an app keeps are in places of its own, and no option of an image or a user can name another one. If this device still has files of an earlier app with the same name, a new one doesn't start. | enforced |
| 38 | Another person with an account on the same device learns the passwords that the user gives to an app | They show in no command line, because Linux shows those to everyone. They are saved in a file that only the user can read. | enforced |
| 39 | A stranger takes over an app that has just become public, because nobody has set up its login yet | No app with a short name starts with a well-known password. The user chooses one beforehand if the app allows it, and otherwise is told to set up the login at once. Before any app becomes public, the question says what strangers could do with it. | enforced |
| 40 | A stranger guesses the password of a public app without end, or uses up the attempts of its user | An app with a short name that limits guesses counts them for the address that Tailscale reports, which strangers can't make up. Some apps have no such limit. Where `sayw run` asks for a password, it takes no less than 10 characters. | enforced |

| 41 | Another app on a phone opens a server, or gives the program behind this app orders | Servers and that program answer at files in the app's own folder, which Android closes to every other app. They open no port except the one for paired devices, which lets nobody else in (row 8). | enforced |
| 42 | A website on a phone uses up its RAM | Android lets nobody limit another program, so each website holds itself to its limit before it lets anyone in, and can't take that back. If the kernel can't enforce it, nothing is hosted. | enforced |
| 43 | A website on a phone is broken into, and changes who may manage the phone | It never changes a file again once it has started, and otherwise only what row 16 says. Everything outside the app is closed to it by Android. | enforced |
| 44 | The battery of a phone overheats or swells, because it works and charges all the time | Servers pause at 45 °C until it has cooled down to 40 °C, and at 15 % without a charger. None starts before the app has said how the battery is. | enforced |
| 45 | The key of a phone is copied to another place, such as a backup or a new phone | It is in a folder that Android leaves out of backups, and the app forbids all of them. | enforced |

## Out of scope

- Someone with physical access to an unlocked device, or with administrator rights on it.
- Flaws inside a website or app the user chooses to host. We limit the damage, not the flaw.
- Large denial-of-service attacks on a home connection.

## Known limits

- The address of a public server is listed in public certificate records, and stays there.
  Strangers and automatic scanners will visit it.
- If the power fails in the last moments of publishing a server, or the program is killed,
  the server can be public although nobody was told. Its user has confirmed it and signed in
  by then, and `sayw list` shows it.
- Tailscale controls all names that end in `.ts.net`. It could have a second certificate
  made for one, and answer in the name of the server. That would show in the same records.
- Tailscale passes on the traffic of a public server without being able to read it. It
  learns the addresses of the visitors, and when they come.
- Whoever gets into the user's Tailscale account can cut off a public server, or give its
  name to another device. They can't reach anything else on this one.
- The Tailscale of a public server belongs to the user's account. Whoever breaks into it
  can also reach the user's other devices in that account, because Tailscale allows this
  unless its user forbids it. Visitors and the server itself can't. A second free account,
  only for public servers, avoids the risk.
- They could also show the user a page that signs in another device than this one.
  Tailscale's page says which device it is. The same goes for whoever breaks into a device
  that this one manages.
- They could fill the disk, because the place for the key has no limit of its own.
- All visitors of a public server look like this device, so the limits in row 23 count for
  all of them together.
- A public link stays with the version of Tailscale that this program brings. A fix there
  arrives with an update of this program.
- Whoever carries or watches the traffic can't read it. They can see that two addresses
  use this program, when, and roughly how much they send.
- Anyone who finds the port of a device can learn its public key, and recognise the
  device by it later. Many calls at once can keep new connections waiting.
- Pairing is only as careful as its user. Someone who talks the user into typing a
  number, or into agreeing, gets in.
- Each paired device can open all servers of the other. Sharing only some of them isn't
  possible yet.
- A device that may manage this one can run any app here, and replace, remove or publish
  every server. Whoever breaks into that device can too, without the questions in rows 1
  and 31.
- As long as there is such a device, the program in row 22 passes its orders on. Whoever
  breaks into that program could then give orders of their own.
- Other people with an account on the same device can see a code that is given to
  `sayw pair`, while that command runs. The number still keeps them out.
- Anyone with an account on a device can open the servers that run on that device.
- Linux before 5.13 can't limit the files that the program in row 22 reads, and before
  6.7 it can't limit its connections.
- Secret files are recognised by name. A password inside `notes.txt` would still be
  published.
- The website server runs as the user who started it. A flaw in it could expose other
  files that user can read, although it couldn't send them anywhere by itself.
- A program that runs as the same user can do whatever that user can, including use
  the dashboard.
- All programs of the app on a phone are the same user to Android. Whoever breaks into a website
  there can read what the app has saved, including the key of the phone, and pass it on to a
  visitor. Only paired devices can visit. Whoever breaks into the program that connects devices
  can also change it.
- The RAM limit of a website on a phone is made for a program that asks for RAM like ours does.
  Someone who breaks into it could get around that. Android then ends apps to get RAM back.
- Android and the makers of phones decide how long an app may work in the background. If the app
  is ended, its servers are off until Android starts it again, or the user does.
- After a restart, a phone with a screen lock has to be unlocked once before its servers come
  back, because Android keeps the files of apps encrypted until then.
- An Arduino UNO Q lets anyone in who connects a cable to its USB port, even after it has a
  password. Arduino has made it so, and the setup leaves it that way.
- The account of an Arduino UNO Q belongs to the group of Docker, so whoever takes over that
  account can also become the administrator of the board. Servers run in it, but the limits in
  rows 6 and 16 keep them away from Docker.
- If Android's tool for USB is already in use when a board is set up, everyone with an account
  on that device can use the board through it, as with every other device on a cable.
- Servers answer over IPv4 only. Another person with an account on the same device
  could wait at the same port over IPv6, which some browsers try first.
- While all 256 connections of a website are in use, more visitors have to wait. Someone
  can keep them busy on purpose. That slows down the website, but not the device.
- An app has only the limits on visitors that it brings itself. If they use up its RAM, it
  stops, and the device keeps working.
- An app answers to any name, unlike a website (row 15). A web page that the user visits
  could point its own domain at this device and read an app that has no login. Some
  browsers ask the user first.
- An app might reach the router through the home's public address, if the router
  answers there. We don't know that address, so we can't block it.
- When the device joins a network with public addresses, an app can reach it for a moment,
  until the new rules are in place. Private address ranges are always blocked.
- The block learns such networks from Linux's main routing table. Some VPNs, and devices
  with several connections, keep networks in other tables. If those have public addresses,
  apps can reach them.
- An upgrade leaves apps running with the program that started them, because one may lose
  files when it stops. A fix in how apps are run counts once they start again.
- An app can look up names, which may include names of devices at home.
- An image is trusted as its publisher made it. We check that the download is
  encrypted and complete, not that the app is honest. That includes the apps with a short
  name: the newest version comes straight from their makers.
- Apps don't get new versions by themselves, and nothing says when there is one. An app with
  a known flaw stays that way until its user runs `sayw update`.
- The settings of an app, such as passwords, are saved without encryption. Whoever can read the
  files of the user can read them.
- A device that may manage this one can give an app another image, which then has the files and
  settings of the app. No order asks for them, but this is a way to read them.
- An image can have any size, so downloading one can fill the disk. So can an app, with files
  that it saves.
- Containers share the host's kernel. A kernel flaw could break their isolation.
- Other containers that the user runs with Podman can have the same user numbers as an app.
  So can an app whose image needs an unusual one, because Podman then chooses its numbers.
  That only matters if one of them breaks out.
- Checks catch known problems and common mistakes. They don't prove there are none.
- A pull request can edit the checks that judge it. Read any change to `.github/`,
  `.githooks/`, `deny.toml` or the lint settings line by line before merging it.
