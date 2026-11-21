//! Sharing to a commons and withdrawing from it, and the helpers that send
//! signed messages to a commons' inbox.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;

use super::{authorised_as, update_member};
use crate::app::{AppState, Shared};
use crate::federation::{self, Sender, ShareFormat};
use crate::form::Form;
use crate::model::{HandleRec, Reach, Version};
use crate::reply::{self, CommonsReply};
use crate::web::layout::{error_page, render, server_error, Page};
use crate::web::pages;
use crate::{handle, now, outbound, room_find};

/// `POST /share` — send the current version to a commons.
pub async fn share(State(st): State<Shared>, headers: HeaderMap, body: String) -> Response {
    let f = Form::parse(&body);
    let h = handle::normalise(&f.one("handle"));
    if !authorised_as(&st, &headers, &f, &h) {
        return error_page(&st.site, "Please sign in as this handle to share.");
    }
    // Two ways to name where to share:
    // - "Join a room": a room's name, found on the Wi-Fi (decision record
    //   0031), with its code typed beside it;
    // - an address, or a room's join link (`…/join/MOON-SALT`), which
    //   carries the room code: one paste fills in both (decision record
    //   0027). A code typed in the box wins.
    let room_name = f.one("room_name");
    let (commons, code_from_link) = if room_name.trim().is_empty() {
        crate::vouching::split_join_link(&f.one("commons_url"))
    } else {
        match find_room(&st, &room_name, &f.one("invite")).await {
            Ok(address) => (address, None),
            Err(why) => return error_page(&st.site, &why),
        }
    };
    if !(commons.starts_with("http://") || commons.starts_with("https://")) {
        return error_page(&st.site, "Enter the full address of a commons, e.g. https://example.proxy.runpod.net");
    }
    let rec = match st.store.handle(&h) {
        Ok(Some(r)) => r,
        Ok(None) => return error_page(&st.site, "Unknown handle."),
        Err(e) => return server_error(&st.site, &e),
    };
    let v = match st.store.current_version(&rec) {
        Ok(Some(v)) => v,
        Ok(None) => return error_page(&st.site, "Publish a profile before sharing it."),
        Err(e) => return server_error(&st.site, &e),
    };
    if v.reach() == Reach::Members {
        return error_page(&st.site, "Members-only profiles stay on your node — they are never shared.");
    }
    let typed = f.one("invite");
    let invite = if typed.trim().is_empty() { code_from_link.unwrap_or_default() } else { typed };
    let sent = send_share(&st, &commons, &rec, &v, Some(&invite)).await;
    let label = crate::web::layout::host_label(&commons);
    match sent {
        Ok((r, format)) if r.status().is_success() => {
            // An older commons took the share without the Held in Common
            // Signals (decision record 0025): say so, rather than let the
            // member think that commons shows them.
            let left_out = !v.held_signals.is_empty() && format != ShareFormat::WithHeldSignals;
            let pending = r.text().await.unwrap_or_default().starts_with("pending");
            // Remember the commons, and whether we're waiting to be listed
            // there (the node follows up; see crate::waiting).
            let remembered = update_member(&st, &h, |r| {
                let r = r.with_shared_to(&commons);
                if pending {
                    r.with_waiting_on(&commons)
                } else {
                    r.without_waiting_on(&commons)
                }
            });
            if let Err(e) = remembered {
                eprintln!("warning: shared, but couldn't remember it for @{h}: {e}");
            }
            let body = if pending {
                pages::shared_pending(&h, &commons, &rec.ed_pub, &f.one("csrf"), left_out)
            } else {
                pages::shared(&h, &commons, left_out)
            };
            render(&st.site, Page::new("Shared", Some(&h), body))
        }
        Ok((r, _)) => {
            let status = r.status();
            let answer = read_reply(r).await;
            error_page(&st.site, &share_refused(status, &answer, &label, &h))
        }
        Err(e) => error_page(&st.site, &e),
    }
}

/// What to tell `@handle` when `label` refused their share with `status` and
/// `answer`. A web page instead of a reason means the address isn't a
/// commons (most often someone's node opened to the room), whatever the
/// status. Pure.
fn share_refused(status: StatusCode, answer: &CommonsReply, label: &str, handle: &str) -> String {
    if *answer == CommonsReply::NotACommons {
        return reply::not_a_commons(label);
    }
    let why = answer.reason_for(label);
    match status {
        StatusCode::FORBIDDEN => format!("{label} didn't accept the invite code: {why}"),
        // A local commons waiting out wrong room codes (decision record 0027)
        // says how long in its reply; pass it on as it is.
        StatusCode::TOO_MANY_REQUESTS => format!("{label} asked us to wait: {why}"),
        StatusCode::CONFLICT if why.contains("newer") => {
            format!("{label} already has a newer version of @{handle}. Publish again, then share.")
        }
        StatusCode::CONFLICT => format!(
            "@{handle} is already used on {label} by someone else. Each commons keeps its handles unique, so this one can't join there — but you can still share it to other commons, or make a new handle for this one."
        ),
        _ => format!("That commons rejected the share (HTTP {}). It may not accept federation.", status.as_u16()),
    }
}

/// Read a commons' reply to something this node sent into a
/// [`CommonsReply`], so only a plain-text reason is ever shown to the member
/// (see [`crate::reply`]). Takes the response by value because reading the
/// body uses it up.
pub(crate) async fn read_reply(response: reqwest::Response) -> CommonsReply {
    // The header is copied out first: `.text()` consumes the response.
    let content_type =
        response.headers().get(reqwest::header::CONTENT_TYPE).and_then(|value| value.to_str().ok()).map(String::from);
    let body = response.text().await.unwrap_or_default();
    reply::read(content_type.as_deref(), &body)
}

/// POST `body` to a commons' `/inbox`, checking first that this server may
/// contact that address (see [`crate::outbound`]). Errors are messages for
/// the member.
pub(crate) async fn post_to_commons(
    st: &AppState,
    commons: &str,
    body: &serde_json::Value,
) -> Result<reqwest::Response, String> {
    post_to_commons_at(st, commons, "/inbox", body, std::time::Duration::from_secs(10)).await
}

/// POST `body` to `path` on a commons (`/inbox`, or `/here/card` and
/// `/here/poll` for "Only while I'm here"), waiting at most `timeout`, after
/// the same address check as every outgoing request (see
/// [`crate::outbound`], decision record 0012). Errors are messages for the
/// member.
pub(crate) async fn post_to_commons_at(
    st: &AppState,
    commons: &str,
    path: &str,
    body: &serde_json::Value,
    timeout: std::time::Duration,
) -> Result<reqwest::Response, String> {
    let policy = st.config.share_policy(st.site.role);
    let client = outbound::client_for(commons, policy).await?;
    client
        .post(format!("{commons}{path}"))
        .json(body)
        .timeout(timeout)
        .send()
        .await
        .map_err(|e| format!("Could not reach that commons: {e}"))
}

/// The address of the room called `name` on this Wi-Fi, for "Join a room"
/// (decision record 0031), after checking `code` looks like a room code.
/// **Sends UDP questions** (see [`room_find::find`]); writes nothing. An
/// error is the sentence to show the member.
async fn find_room(st: &AppState, name: &str, code: &str) -> Result<String, String> {
    // Check the code first: no point searching the Wi-Fi for a room the
    // member can't join yet.
    if code.trim().is_empty() {
        return Err("Type the room code from the host's screen too: two words, like MOON-SALT.".into());
    }
    if !crate::vouching::looks_like_room_code(code) {
        return Err(format!(
            "\u{201c}{}\u{201d} doesn't look like a room code. It's two words on the host's screen, like MOON-SALT.",
            code.trim()
        ));
    }
    let name = name.trim();
    match room_find::find(name, st.config.room_find_port).await? {
        room_find::Found::Room(address) => Ok(address),
        room_find::Found::Nothing => Err(format!(
            "No room called \u{201c}{name}\u{201d} answered on this Wi-Fi. Check the name on the host's screen, \
             and that you're on the same Wi-Fi as the host. Or ask for the room's link and paste it instead."
        )),
        room_find::Found::Several => Err(format!(
            "More than one computer on this Wi-Fi says it's \u{201c}{name}\u{201d}. Ask the host for the room's link and paste it instead."
        )),
    }
}

/// Share a version to a commons in the newest format it accepts, and say
/// which that was. The formats come from [`federation::share_attempts`],
/// newest first: `ProfileV2` (with Held in Common Signals, decision record
/// 0025, only when there are some), then `Profile` (`hic/v1`, every field
/// signed), then version 0. A commons that doesn't understand a format
/// answers 400; then the next older one is sent, so sharing keeps working
/// while commons are upgraded. Any other answer is final.
pub(crate) async fn send_share(
    st: &AppState,
    commons: &str,
    rec: &HandleRec,
    v: &Version,
    invite: Option<&str>,
) -> Result<(reqwest::Response, ShareFormat), String> {
    let sender = Sender { base_url: &st.config.base_url, instance: &st.site.instance };
    // An invite code, if the member has one, travels alongside (decision record 0011).
    let with_invite = |mut m: serde_json::Value| {
        if let Some(code) = invite.filter(|c| !c.trim().is_empty()) {
            m["invite"] = serde_json::json!(code.trim());
        }
        m
    };
    // `peekable` lets the loop ask whether an older format is left to try.
    let mut attempts = federation::share_attempts(&sender, rec, v)?.into_iter().peekable();
    while let Some((format, message)) = attempts.next() {
        let r = post_to_commons(st, commons, &with_invite(message)).await?;
        if r.status() == StatusCode::BAD_REQUEST && attempts.peek().is_some() {
            continue;
        }
        return Ok((r, format));
    }
    Err("There was nothing to share.".into())
}

/// `POST /withdraw` — ask a commons to remove this member's shared copy.
pub async fn withdraw(State(st): State<Shared>, headers: HeaderMap, body: String) -> Response {
    let f = Form::parse(&body);
    let h = handle::normalise(&f.one("handle"));
    if !authorised_as(&st, &headers, &f, &h) {
        return error_page(&st.site, "Please sign in as this handle to withdraw.");
    }
    let commons = f.one("commons_url").trim_end_matches('/').to_string();
    let rec = match st.store.handle(&h) {
        Ok(Some(r)) => r,
        Ok(None) => return error_page(&st.site, "Unknown handle."),
        Err(e) => return server_error(&st.site, &e),
    };
    if !rec.shared_to.contains(&commons) {
        return error_page(&st.site, "You haven't shared to that commons from here.");
    }
    let message = match federation::build_withdraw(&rec, &commons, now()) {
        Ok(m) => m,
        Err(e) => return server_error(&st.site, &format!("@{h}: {e}")),
    };
    let sent = post_to_commons(&st, &commons, &message).await;
    let label = crate::web::layout::host_label(&commons);
    match sent {
        Ok(r) if r.status().is_success() => {
            if let Err(e) = update_member(&st, &h, |r| r.without_shared_to(&commons)) {
                eprintln!("warning: withdrawn, but couldn't update the list for @{h}: {e}");
            }
            // The commons removed this member's stories with the profile.
            if let Err(e) = super::story::forget_shares(&st, &h, Some(&commons)) {
                eprintln!("warning: withdrawn, but {e}");
            }
            render(&st.site, Page::new("Withdrawn", Some(&h), pages::withdrawn(&h, &label)))
        }
        Ok(r) => {
            let why = read_reply(r).await.reason_for(&label);
            error_page(&st.site, &format!("{label} didn't accept the withdrawal: {why}"))
        }
        Err(e) => error_page(&st.site, &e),
    }
}
