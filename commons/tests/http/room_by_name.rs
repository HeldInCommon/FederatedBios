//! Joining a room by its name and a two-word code (decision record 0031):
//! a node asks "who is hosting spark?" over UDP, the room's commons answers
//! with its address, and the node shares there with the code, as if the
//! room's link had been pasted.
//!
//! These run a real commons on a TCP port and a real UDP answerer, each
//! test on its own UDP port so they can run side by side. The node's
//! question reaches the commons through `127.0.0.1` (a broadcast may not
//! leave a test machine), which is the path a host's own node takes.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::http::StatusCode;
use hic_commons::app::{router, AppState};
use hic_commons::config::Config;
use hic_commons::role::Role;
use hic_commons::store::Store;

use crate::common::*;

/// A free UDP port on this computer, for one test's room searches.
async fn free_udp_port() -> u16 {
    let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    socket.local_addr().unwrap().port()
}

/// A commons called `name`, open to the room with room code `code`, on a
/// real TCP port, answering room searches on UDP `find_port`. Returns its
/// store.
async fn room_on_a_port(name: &str, code: &str, find_port: u16) -> Store {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let dir = std::env::temp_dir().join(format!("hic-http-roomname-{}", hic_commons::sessions::random_hex(6)));
    let store = Store::open(&dir).unwrap();
    let settings: Vec<(&str, String)> = vec![
        ("HIC_ROOM", "1".into()),
        ("HIC_ROOM_CODE", code.into()),
        ("HIC_ROOM_ADDRESS", url.clone()),
        ("HIC_BASE_URL", url.clone()),
        ("HIC_INSTANCE", name.into()),
        ("HIC_ROOM_FIND_PORT", find_port.to_string()),
    ];
    let config = Config::from_lookup(move |k| settings.iter().find(|(name, _)| *name == k).map(|(_, v)| v.clone()));
    let state = Arc::new(AppState::new(config, Role::Commons, store.clone()));
    tokio::spawn(hic_commons::room_find::answer_finders(state.clone()));
    let serving = router(state).into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, serving).await.unwrap() });
    // Give the UDP answerer a moment to start listening.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    store
}

/// A node with `ana` signed in, searching for rooms on UDP `find_port`.
/// Returns the node, its session and the CSRF token.
async fn node_with_ana(find_port: u16) -> (axum::Router, String, String) {
    let port = find_port.to_string();
    let (node, _) = server_with(Role::Node, &[("HIC_ROOM_FIND_PORT", &port)]);
    let sid = join_and_publish(&node, "ana", "public").await;
    let csrf = csrf_in(&send(&node, get("/@ana?tab=sharing", Some(&sid))).await.text);
    (node, sid, csrf)
}

/// Press "Join the room" as `ana` with `room_name` and `code`; returns the
/// page that comes back.
async fn join(node: &axum::Router, sid: &str, csrf: &str, room_name: &str, code: &str) -> Reply {
    let body = format!("handle=ana&csrf={csrf}&room_name={room_name}&invite={code}");
    send(node, post_form("/share", &body, Some(sid))).await
}

#[tokio::test]
async fn a_node_joins_a_room_by_its_name_and_two_word_code() {
    let find_port = free_udp_port().await;
    let commons = room_on_a_port("Thursday session", "MOON-SALT", find_port).await;
    let (node, sid, csrf) = node_with_ana(find_port).await;

    // Typed loosely, as people do: any case, a space instead of a dash.
    let r = join(&node, &sid, &csrf, "thursday+session", "moon+salt").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert!(r.text.contains("Shared"), "{}", r.text);
    assert!(commons.remotes().iter().any(|e| e.handle == "ana"), "listed straight away, as with the link");
}

#[tokio::test]
async fn a_wrong_code_is_refused_by_the_room_as_usual() {
    let find_port = free_udp_port().await;
    let commons = room_on_a_port("spark", "MOON-SALT", find_port).await;
    let (node, sid, csrf) = node_with_ana(find_port).await;
    let r = join(&node, &sid, &csrf, "spark", "PEAR-SALT").await;
    assert!(!r.text.contains("Shared to"), "{}", r.text);
    assert!(!commons.remotes().iter().any(|e| e.handle == "ana"));
}

#[tokio::test]
async fn a_name_nobody_answers_to_says_so() {
    let find_port = free_udp_port().await;
    let _commons = room_on_a_port("spark", "MOON-SALT", find_port).await;
    let (node, sid, csrf) = node_with_ana(find_port).await;
    let r = join(&node, &sid, &csrf, "ember", "MOON-SALT").await;
    assert!(r.text.contains("No room called"), "{}", r.text);
    assert!(r.text.contains("same Wi-Fi"));
}

#[tokio::test]
async fn a_room_name_needs_its_code_before_anything_is_searched() {
    let (node, sid, csrf) = node_with_ana(free_udp_port().await).await;
    let r = join(&node, &sid, &csrf, "spark", "").await;
    assert!(r.text.contains("Type the room code"), "{}", r.text);
    let r = join(&node, &sid, &csrf, "spark", "hello").await;
    assert!(r.text.contains("doesn&#39;t look like a room code") || r.text.contains("doesn't look like a room code"));
}

#[tokio::test]
async fn the_share_panel_offers_joining_a_room() {
    let (node, sid, _) = node_with_ana(free_udp_port().await).await;
    let page = send(&node, get("/@ana?tab=sharing", Some(&sid))).await.text;
    assert!(page.contains("Join a room") && page.contains(r#"name="room_name""#));
    assert!(page.contains(r#"<label class="field-label" for="room_code">Room code</label>"#), "a visible label");
}

#[tokio::test]
async fn the_room_page_shows_the_name_and_code_to_type() {
    let find_port = free_udp_port().await;
    let dir = std::env::temp_dir().join(format!("hic-http-roomname-{}", hic_commons::sessions::random_hex(6)));
    let store = Store::open(&dir).unwrap();
    let config = Config::from_lookup(move |k| match k {
        "HIC_ROOM" => Some("1".into()),
        "HIC_ROOM_CODE" => Some("MOON-SALT".into()),
        "HIC_ROOM_ADDRESS" => Some("http://192.168.1.23:8180".into()),
        "HIC_INSTANCE" => Some("spark".into()),
        "HIC_ROOM_FIND_PORT" => Some(find_port.to_string()),
        _ => None,
    });
    let commons = router(Arc::new(AppState::new(config, Role::Commons, store)));
    // From the owner's own computer: the room page isn't for the room.
    let mut request = get("/room", None);
    request.extensions_mut().insert(axum::extract::ConnectInfo("127.0.0.1:50000".parse::<SocketAddr>().unwrap()));
    let page = send(&commons, request).await.text;
    assert!(page.contains("MOON-SALT") && page.contains("Room name") && page.contains(">spark<"), "{page}");
    assert!(page.contains("http://192.168.1.23:8180/join/MOON-SALT"), "the link reads as words too");
}
