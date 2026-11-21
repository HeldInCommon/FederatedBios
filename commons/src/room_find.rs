//! Finding a room by its name on the Wi-Fi (decision record 0031), so people
//! type "spark" and `MOON-SALT` instead of `http://192.168.1.23:8180`.
//!
//! How it works, in two short messages over UDP on one port
//! ([`DEFAULT_PORT`], or `HIC_ROOM_FIND_PORT`):
//!
//! 1. A member's node sends **"who is hosting *spark*?"** to everyone on the
//!    Wi-Fi at once (a *broadcast* to `255.255.255.255`), and to this
//!    computer, in case the room is hosted here.
//! 2. A local commons that's open to the room and called "spark" answers
//!    **"I am, at `http://192.168.1.23:8180`"**. Nobody else answers.
//!
//! The node then shares to that address with the room code, as if the link
//! had been pasted. The code itself never travels in these messages.
//!
//! What it guards against, and what it doesn't:
//! - Only computers on a local network (or this one) are answered, never
//!   Tailscale's `100.64/10` or the internet, so a room is found only by the
//!   people in it (decision record 0027 keeps rooms off Tailscale too).
//! - An answer must name the address it came from: a computer can only say
//!   "the room is *here*", not point people at a third machine.
//! - Two different computers claiming the same name is refused, with a plain
//!   message, rather than guessing which is real.
//! - While the real room answers, an impostor answering for the same name
//!   only makes the search refuse. When the real room *isn't* answering, an
//!   impostor could collect the codes people type. In a room we trust
//!   moderately (decision record 0027) that's a nuisance, not a breach: the
//!   code admits people to a commons that closes when the session ends.
//!
//! The rules are pure functions; [`answer_finders`] (a commons) and [`find`]
//! (a node) are the only places that touch the network, and say so.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::UdpSocket;

use crate::app::AppState;
use crate::outbound;

/// The UDP port rooms are found on, unless `HIC_ROOM_FIND_PORT` says
/// otherwise. Any free port would do; this one is unassigned.
pub const DEFAULT_PORT: u16 = 41414;

/// How long a node waits for answers. A computer on the same Wi-Fi answers
/// in milliseconds; this leaves room for a slow router.
pub const WAIT: Duration = Duration::from_millis(1500);

/// The first line of a question, with its format version.
const ASK: &str = "HIC-ROOM-FIND/1";

/// The first line of an answer, with its format version.
const HERE: &str = "HIC-ROOM-HERE/1";

/// The largest message either side reads. Names and addresses are short;
/// anything longer isn't ours.
const MAX_MESSAGE: usize = 512;

/// A name made comparable: only its letters and digits, in lower case, so
/// "Ana's Laptop", "anas laptop" and "ANAS-LAPTOP" are the same room.
fn comparable(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Are these the same room name, the way people type it? An empty name
/// matches nothing. Pure.
pub fn same_name(a: &str, b: &str) -> bool {
    let a = comparable(a);
    !a.is_empty() && a == comparable(b)
}

/// The question a node sends: "who is hosting `name`?". Pure.
pub fn question(name: &str) -> Vec<u8> {
    format!("{ASK}\n{}", name.trim()).into_bytes()
}

/// The name asked for in a question, if `bytes` is one. Pure.
pub fn read_question(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    let (first, name) = text.split_once('\n')?;
    (first == ASK && !name.trim().is_empty()).then(|| name.trim().to_string())
}

/// May a question from `sender` be answered? Only from this computer or a
/// local network, and not from Tailscale's `100.64/10`. Pure.
pub fn may_ask(sender: IpAddr) -> bool {
    let tailscale = matches!(sender, IpAddr::V4(v4) if v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1]));
    match outbound::kind(sender) {
        outbound::Kind::Loopback => true,
        outbound::Kind::Private => !tailscale,
        _ => false,
    }
}

/// What a commons called `my_name`, reached in the room at `my_address`,
/// answers to a question for `asked`: "I am, at `my_address`", or nothing
/// when the name isn't its own. Pure.
pub fn answer_for(asked: &str, my_name: &str, my_address: &str) -> Option<Vec<u8>> {
    same_name(asked, my_name).then(|| format!("{HERE}\n{my_name}\n{my_address}").into_bytes())
}

/// The address in an answer from `from` to a question for `wanted`, if it
/// is one: the right format, the right name, a web address, and that
/// address on the computer that sent it (or anywhere, when it came from
/// this computer, which answers for its own Wi-Fi address). Pure.
pub fn read_answer(bytes: &[u8], from: IpAddr, wanted: &str) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.lines();
    if lines.next()? != HERE || !same_name(lines.next()?, wanted) {
        return None;
    }
    let address = lines.next()?.trim().trim_end_matches('/');
    let url = reqwest::Url::parse(address).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    // `host_str` gives an IPv6 address in brackets; take them off to parse it.
    let host: IpAddr = url.host_str()?.trim_start_matches('[').trim_end_matches(']').parse().ok()?;
    (host == from || from.is_loopback()).then(|| address.to_string())
}

/// What a search for a room found.
#[derive(Debug, PartialEq, Eq)]
pub enum Found {
    /// No room by that name answered.
    Nothing,
    /// One room, at this address.
    Room(String),
    /// More than one computer says it's that room: don't guess.
    Several,
}

impl Found {
    /// Sort the addresses that answered (the same one may answer twice,
    /// once on the Wi-Fi and once on this computer). Pure.
    pub fn from_answers(mut addresses: Vec<String>) -> Found {
        addresses.sort();
        addresses.dedup();
        match addresses.len() {
            0 => Found::Nothing,
            1 => Found::Room(addresses.remove(0)),
            _ => Found::Several,
        }
    }
}

/// On a local commons open to the room: answer questions for its name, for
/// as long as the server runs. **Listens on UDP and sends answers**; writes
/// nothing. If the port is taken (another app on this computer is already
/// hosting a room), it says so in the log and stops: the room's link and QR
/// code still work.
///
/// It listens on every address (`0.0.0.0`) because a broadcast doesn't reach
/// a socket bound to one address on macOS or Linux; [`may_ask`] decides who
/// is answered.
pub async fn answer_finders(st: Arc<AppState>) {
    let (Some(address), true) = (st.config.room_address.clone(), st.config.room_code.is_some()) else { return };
    let port = st.config.room_find_port;
    let socket = match UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port)).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("hic-commons: can't answer room-name searches on UDP port {port}: {e}");
            return;
        }
    };
    println!("hic-commons: answering searches for the room \"{}\" on UDP port {port}", st.site.instance);
    let mut buf = [0u8; MAX_MESSAGE];
    loop {
        let Ok((len, sender)) = socket.recv_from(&mut buf).await else { continue };
        if !may_ask(sender.ip()) {
            continue;
        }
        let Some(asked) = read_question(&buf[..len]) else { continue };
        if let Some(reply) = answer_for(&asked, &st.site.instance, &address) {
            // A failed answer only means that node finds nothing and says so.
            let _ = socket.send_to(&reply, sender).await;
        }
    }
}

/// On a node: ask the Wi-Fi and this computer who is hosting `name`, wait
/// [`WAIT`] for answers, and say what was found. **Sends UDP questions**
/// (one broadcast, one to this computer); writes nothing. An error is a
/// plain sentence for the member.
pub async fn find(name: &str, port: u16) -> Result<Found, String> {
    let socket = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))
        .await
        .map_err(|_| "This computer couldn't look for rooms on the Wi-Fi.".to_string())?;
    // Sending to `255.255.255.255` needs permission from the system first.
    socket.set_broadcast(true).map_err(|_| "This computer couldn't look for rooms on the Wi-Fi.".to_string())?;
    let ask = question(name);
    let everyone = SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), port);
    let this_computer = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    // Either may fail (no Wi-Fi, say) while the other works.
    let sent_wifi = socket.send_to(&ask, everyone).await.is_ok();
    let sent_here = socket.send_to(&ask, this_computer).await.is_ok();
    if !sent_wifi && !sent_here {
        return Err("This computer couldn't look for rooms. Check it's connected to the Wi-Fi.".into());
    }

    // Collect answers until the wait is over.
    let mut addresses = Vec::new();
    let mut buf = [0u8; MAX_MESSAGE];
    let deadline = tokio::time::Instant::now() + WAIT;
    while let Ok(Ok((len, from))) = tokio::time::timeout_at(deadline, socket.recv_from(&mut buf)).await {
        if let Some(address) = read_answer(&buf[..len], from.ip(), name) {
            addresses.push(address);
        }
    }
    Ok(Found::from_answers(addresses))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An IP address written in a test.
    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn names_match_however_they_are_typed() {
        assert!(same_name("Ana's Laptop", "anas laptop"));
        assert!(same_name(" spark ", "SPARK"));
        assert!(same_name("Thursday session", "thursday-session"));
        assert!(!same_name("spark", "sparks"));
        assert!(!same_name("", ""), "an empty name finds nothing");
        assert!(!same_name("!!!", "???"));
    }

    #[test]
    fn a_question_reads_back_and_anything_else_is_ignored() {
        assert_eq!(read_question(&question("  spark ")), Some("spark".into()));
        assert_eq!(read_question(b"HIC-ROOM-FIND/1\n   "), None, "no name");
        assert_eq!(read_question(b"HIC-ROOM-FIND/2\nspark"), None, "a format we don't know");
        assert_eq!(read_question(b"GET / HTTP/1.1"), None);
        assert_eq!(read_question(&[0xff, 0xfe]), None, "not text");
    }

    #[test]
    fn only_this_computer_and_local_networks_are_answered() {
        for yes in ["127.0.0.1", "192.168.1.40", "10.0.0.5", "172.20.10.3", "::1"] {
            assert!(may_ask(ip(yes)), "{yes}");
        }
        for no in ["100.101.102.103", "8.8.8.8", "169.254.169.254", "0.0.0.0"] {
            assert!(!may_ask(ip(no)), "{no}");
        }
    }

    #[test]
    fn a_commons_answers_only_to_its_own_name() {
        let reply = answer_for("SPARK", "spark", "http://192.168.1.23:8180").unwrap();
        assert_eq!(read_answer(&reply, ip("192.168.1.23"), "spark"), Some("http://192.168.1.23:8180".into()));
        assert!(answer_for("ember", "spark", "http://192.168.1.23:8180").is_none());
    }

    #[test]
    fn an_answer_can_only_point_at_the_computer_that_sent_it() {
        let elsewhere = answer_for("spark", "spark", "http://192.168.1.99:8180").unwrap();
        assert_eq!(read_answer(&elsewhere, ip("192.168.1.23"), "spark"), None, "a third computer");
        assert_eq!(
            read_answer(&elsewhere, ip("127.0.0.1"), "spark"),
            Some("http://192.168.1.99:8180".into()),
            "this computer answers with its Wi-Fi address"
        );
    }

    #[test]
    fn an_answer_for_another_name_or_in_another_shape_is_ignored() {
        let reply = answer_for("spark", "spark", "http://192.168.1.23:8180").unwrap();
        assert_eq!(read_answer(&reply, ip("192.168.1.23"), "ember"), None);
        assert_eq!(read_answer(b"HIC-ROOM-HERE/1\nspark\nfile:///etc", ip("192.168.1.23"), "spark"), None);
        assert_eq!(read_answer(b"HIC-ROOM-HERE/1\nspark\nnot an address", ip("192.168.1.23"), "spark"), None);
        assert_eq!(read_answer(b"HIC-ROOM-HERE/1\nspark", ip("192.168.1.23"), "spark"), None);
    }

    #[test]
    fn one_answer_is_a_room_two_are_refused() {
        assert_eq!(Found::from_answers(vec![]), Found::Nothing);
        let twice = vec!["http://192.168.1.23:8180".to_string(), "http://192.168.1.23:8180".to_string()];
        assert_eq!(Found::from_answers(twice), Found::Room("http://192.168.1.23:8180".into()));
        let two = vec!["http://192.168.1.23:8180".to_string(), "http://192.168.1.40:8180".to_string()];
        assert_eq!(Found::from_answers(two), Found::Several);
    }
}
