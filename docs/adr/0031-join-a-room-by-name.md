# 0031. Joining a room by its name and a two-word code

- **Status:** Accepted (built)
- **Date:** 2026-11-21
- **Amends:** [0027](0027-open-to-the-room.md) (D4: the room code's shape,
  and how a node finds the room)

## Context
In class, joining the host's room meant pasting a link such as
`http://172.20.10.10:8180/join/KTRMWX`, or typing the address and a six-letter
code. Phoenix saw a lot of people typing addresses like `127.0.0.1` by hand,
which is slow and easy to get wrong. Phoenix asked that people type only the
room's name and a short code made of a word, with the rest hidden.

Phoenix chose (21 November 2026): find the room with a **broadcast on the
Wi-Fi**, not Bonjour (a new dependency) or the project's online commons (needs
the internet, and would send room addresses to our server); a code of **two
short words**, not one four-letter word, which would make guessing too easy;
and **only for joining a room**, not for visiting a classmate's node.

## Decision
**D1. Two-word room codes.** The app picks two words from
`commons/room-words.txt` (about 1,100 short, everyday words), using the
operating system's random source: `MOON-SALT`. Capitals, spaces and dashes
don't matter when typing it (`moon salt` matches). The join link reads
`…/join/MOON-SALT`. Older six-letter codes are still understood, so links from
an older app keep working.

**D2. Finding a room by name.** Under **Sharing → Join a room**, a member types
the room's name (the local commons' name, shown as **Room name** on the room
page) and its code. Their node sends one UDP question, "who is hosting
*spark*?", to everyone on the Wi-Fi (`255.255.255.255`) and to this computer,
on port 41414 (`HIC_ROOM_FIND_PORT`), and waits 1.5 seconds. A commons open to
the room with that name answers with its room address. The node then shares
there with the code, as if the link had been pasted. Names match ignoring case,
spaces and punctuation. The code never travels in these messages.
`commons/src/room_find.rs`.

**D3. Who is answered, and which answers count.** A commons answers only
questions from this computer or a local network (`10/8`, `172.16/12`,
`192.168/16`, `fc00::/7`), not Tailscale's `100.64/10` or the internet. A node
accepts an answer only if the address it gives is on the computer that sent
it (or the answer came from this computer). If two computers claim the same
name, the node doesn't guess: it asks the member to use the link instead.

## Why
Two words are as quick to read off a projector and type as six letters, and
far easier to say aloud. With 1,100 words there are over a million codes; the
room already stops a code after 200 wrong guesses (0027), so a guesser's
chance is about 1 in 6,500. A single four-letter word would have given about
1 in 8.

A broadcast needs nothing but the standard library and stays in the room.
Every computer in a room shares the Wi-Fi already, which is what the room code
assumes.

## Consequences
- **Someone in the room could pretend to be the room.** A node listens for the
  whole 1.5 seconds, so while the real host is answering, a second answer for
  the same name makes the search refuse (D3). An impostor only wins when the
  real room isn't answering (closed, or not started yet): then people would
  share their public profile and the code they typed to the impostor, who
  could use the code once the real room opens. In a room we trust moderately
  (0027) that's a nuisance, not a breach: the code admits people to a commons
  that closes after the session, and the host sees who is listed.
- **Some Wi-Fi blocks it.** Networks that isolate devices (hotels, some
  institutions) drop broadcasts. Most of them also block the room's link, but
  where the link works and the search doesn't, the join link and QR code are
  still on the room page.
- **One host per computer.** Only one program can answer on the UDP port. A
  second app hosting a room on the same computer (a test build) logs that it
  can't answer searches; its link still works.
- **Firewalls.** The answer comes in on UDP to the same program that already
  takes the room's connections, so an app the firewall already allows needs
  nothing more. To check on real machines: macOS's Local Network permission
  covers broadcasts, and Windows' rule for the app covers UDP on a private
  network.
- Tests: `commons/src/room_code.rs`, `commons/src/room_find.rs` (each rule),
  `commons/tests/http/room_by_name.rs` (a real commons answering on UDP and a
  node joining by name; a wrong code; a name nobody answers to; a missing
  code), and `src-tauri/src/room.rs` (codes are two words from the list).

## Alternatives considered
Bonjour/mDNS (rejected for now: a new dependency, and blocked by the same
networks); looking rooms up on the project's online commons (rejected: needs
the internet and sends room addresses to our server); a single four-letter
word (rejected: about 1 in 8 for a guesser); a name only, with no code
(rejected: anyone in range could join).
