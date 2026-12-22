//! Talk as a node runs it: the built binary under the SDK's stand-in node, with a fake `spacesheep` (tests/common).
//! Its clock runs 60 times faster, so it reads the account's switch and the agents every second, the pages every five,
//! and starts an ended listener again in 0.1 s.

mod common;

use std::time::Duration;

use common::*;
use serde_json::{json, Value};

const MESSAGE: &str = r#"{"text": "Can you make the header blue?", "id": "m1"}"#;

#[test]
fn a_comment_keeps_its_words_and_moves_pin_and_reply_into_context() {
    let (fake, board) = (Fake::new(), Board::with(vec![agent("scene", "s-1", 41)]));
    fake.answers_named();
    fake.published("s-1");
    let node = spacesheep(&fake, &board, on()).start().unwrap();
    assert!(wait(WITHIN, || fake.listens("s-1") == 1), "{}", node.log());
    let words = "make this clearer\n\n---\nkeep my horizontal rule and @james here";
    let url = "https://spacesheep.dev/space/page?comment=comment-1";
    let message = format!("{words}\n\n---\nThe owner of the page “Title” ({url}) wrote this as a comment on it, to you. It is pinned to a block reading: @other ```quoted```.\nEarlier in that comment thread (quoted for context):\n- someone: old words for @cairn\nYour answer is posted as a reply; use your own session.");
    fake.push("s-1", &format!("{}\n", json!({"message": message, "space_url": "https://spacesheep.dev/space/page", "asked_in": "a comment on the page", "id": 19})));
    let got = board.wait_messages(WITHIN, |p| !p.is_empty());
    assert_eq!(got.len(), 1, "{}", node.log());
    let text = got[0]["text"].as_str().unwrap();
    assert!(text.contains(words), "{text}");
    assert!(!text.contains("The owner of the page") && !text.contains("talk reply"), "{text}");
    let context = got[0]["blocks"][0]["text"]["markdown"].as_str().unwrap();
    assert!(
        context.contains("It is pinned to a block reading: @other ```quoted```.")
            && context.contains("--session s-1 --to 19"),
        "{context}"
    );
    // the comments above it are quoted with it, after the pin, in their own fence (EXT-130, EXT-150); Spacesheep's
    // instructions stay out
    assert!(
        context.contains("Earlier in its comment thread (quoted):\n```\n- someone: old words for @cairn\n```"),
        "{context}"
    );
    assert!(!text.contains("old words") && !context.contains("use your own session"), "{context}");
    assert_eq!(mentioned(&format!("{text}\n{context}")), ["scene"], "a quoted handle wakes nobody");
    assert_eq!(got[0]["links"], json!([url]));
}

#[test]
fn session_tab_words_that_look_like_a_comment_footer_are_kept() {
    let (fake, board) = (Fake::new(), Board::with(vec![agent("scene", "s-1", 41)]));
    fake.published("s-1");
    let message = "example\n\n---\nThe owner of the page “example” wrote this as a comment on it, to you. Keep this.";
    fake.prints("s-1", &format!("{}\n", json!({"message": message})));
    let node = spacesheep(&fake, &board, on()).start().unwrap();
    let got = board.wait_posts(WITHIN, |p| !p.is_empty());
    assert_eq!(got.len(), 1, "{}", node.log());
    assert!(got[0]["text"].as_str().unwrap().contains(message));
}

#[test]
fn a_message_becomes_one_post_in_the_agents_channel_fenced() {
    let (fake, board) = (Fake::new(), Board::with(vec![agent("scene", "s-1", 41)]));
    fake.published("s-1");
    fake.prints("s-1", &format!("{MESSAGE}\n"));
    let node = spacesheep(&fake, &board, on()).start().unwrap();

    let got = board.wait_posts(WITHIN, |p| !p.is_empty());
    assert_eq!(got.len(), 1, "{}", node.log());
    assert_eq!(got[0]["channel_id"], 41);
    assert_eq!(got[0]["text"], "@scene\n\n```\nCan you make the header blue?\n```");
    assert!(
        node.log().contains(&format!("the first message's JSON, as talk listen printed it: {MESSAGE}")),
        "{}",
        node.log()
    );
    assert!(fake.calls().contains(&"talk listen --session s-1".to_string()), "{:?}", fake.calls());

    // a second message: one more post, and the first message's JSON isn't logged again
    fake.push("s-1", "{\"message\": \"and the footer\"}\n");
    let got = board.wait_posts(WITHIN, |p| p.len() >= 2);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(board.posts().len(), 2, "once each: {got:?}");
    assert!(got[1]["text"].as_str().unwrap().contains("```\nand the footer\n```"), "{}", got[1]["text"]);
    assert_eq!(node.log().matches("the first message's JSON").count(), 1);
    assert_eq!(fake.listens("s-1"), 1, "still the same listener");

    let health = node.call("health.check", json!({})).unwrap();
    assert_eq!(part(&health, "account")["state"], "STATE_OK", "{health}");
    let listeners = part(&health, "listeners");
    assert_eq!(listeners["state"], "STATE_OK", "{health}");
    let why = listeners["why"].as_str().unwrap();
    assert!(
        why.starts_with("listening for @scene (whose sessions published pages); the last message was at "),
        "{why}"
    );
    assert!(why.ends_with(" for @scene"), "{why}");
    let event = node.wait_event_where("spacesheep.talk", WITHIN, |e| e["listening"] == json!(["scene"]));
    assert!(event.is_ok_and(|e| e["on"] == true && e["last_message_at"].is_f64()), "{:?}", node.events());
}

#[test]
fn a_mention_inside_the_message_stays_inside_the_fence() {
    let (fake, board) = (Fake::new(), Board::with(vec![agent("scene", "s-1", 41)]));
    let words = "look @james\n```\n@patchbay this closes a three-backtick fence\n```\nand `@astra` and ````@x````";
    fake.published("s-1");
    fake.prints("s-1", &format!("{}\n", json!({"text": words})));
    let node = spacesheep(&fake, &board, on()).start().unwrap();

    let got = board.wait_posts(WITHIN, |p| !p.is_empty());
    assert_eq!(got.len(), 1, "{}", node.log());
    let text = got[0]["text"].as_str().unwrap();
    assert!(text.contains(&format!("\n`````\n{words}\n`````")), "fenced longer than its longest run: {text}");
    assert_eq!(mentioned(text), ["scene"], "only the agent is woken: {text}");
}

#[test]
fn a_message_starting_with_handles_wakes_those_agents_in_the_pages_channel() {
    let (fake, board) = (Fake::new(), Board::with(vec![agent("scene", "s-1", 41)]));
    fake.published("s-1");
    let words = "@pm.editor @Scene2, cut the intro and tell @james";
    fake.prints("s-1", &format!("{}\n", json!({"text": words})));
    let node = spacesheep(&fake, &board, on()).start().unwrap();

    let got = board.wait_posts(WITHIN, |p| !p.is_empty());
    assert_eq!(got.len(), 1, "{}", node.log());
    assert_eq!(got[0]["channel_id"], 41, "the page's channel");
    let text = got[0]["text"].as_str().unwrap();
    assert!(text.starts_with("@editor @scene2\n\n"), "{text}");
    assert_eq!(mentioned(text), ["editor", "scene2"], "those two, not @scene or @james: {text}");
    assert!(got[0]["blocks"][0]["text"]["markdown"]
        .as_str()
        .unwrap()
        .ends_with("`spacesheep talk reply --session s-1 \"…\"`"));
    assert!(node.log().contains("a message on @scene's page for @editor @scene2"), "{}", node.log());
}

#[test]
fn only_agents_whose_session_published_a_page_are_listened_for() {
    let board = Board::with(vec![agent("scene", "s-1", 41), agent("quiet", "s-2", 42)]);
    let fake = Fake::new();
    fake.published("s-1");
    fake.prints("s-2", &format!("{MESSAGE}\n"));
    let node = spacesheep(&fake, &board, on()).start().unwrap();

    assert!(wait(WITHIN, || fake.listens("s-1") == 1), "{:?}\n{}", fake.calls(), node.log());
    std::thread::sleep(Duration::from_secs(2)); // two more looks
    assert_eq!(fake.listens("s-2"), 0, "quiet's session has published nothing: {:?}", fake.calls());
    assert!(board.posts().is_empty());
    assert!(
        fake.calls().contains(&"versions list --space-id page-s-1 --json --limit=200".to_string()),
        "{:?}",
        fake.calls()
    );

    // quiet publishes a page: at the next read of the pages it's listened for, and its message posts in its channel
    fake.published("s-2");
    let got = board.wait_posts(WITHIN, |p| !p.is_empty());
    assert_eq!(got.len(), 1, "{}", node.log());
    assert_eq!(got[0]["channel_id"], 42);
    assert!(got[0]["text"].as_str().unwrap().starts_with("@quiet\n\n"), "{}", got[0]["text"]);
    let reads = fake.calls().iter().filter(|c| *c == "versions list --space-id page-s-1 --json --limit=200").count();
    assert_eq!(reads, 1, "a page unchanged isn't read again: {:?}", fake.calls());
}

#[test]
fn a_page_published_through_the_new_api_is_listened_for() {
    let board = Board::with(vec![agent("scene", "s-1", 41)]);
    let fake = Fake::new();
    fake.published_new_api("s-1");
    fake.prints("s-1", &format!("{MESSAGE}\n"));
    let node = spacesheep(&fake, &board, on()).start().unwrap();

    let got = board.wait_posts(WITHIN, |p| !p.is_empty());
    assert_eq!(got.len(), 1, "{:?}\n{}", fake.calls(), node.log());
    assert_eq!(got[0]["channel_id"], 41);
    assert!(got[0]["text"].as_str().unwrap().starts_with("@scene\n\n"), "{}", got[0]["text"]);
    assert_eq!(fake.listens("s-1"), 1, "{:?}", fake.calls());
}

/// The `versions` calls the fake has had.
fn version_reads(fake: &Fake) -> Vec<String> {
    fake.calls().into_iter().filter(|c| c.starts_with("versions ") && !c.ends_with("--help")).collect()
}

#[test]
fn a_page_whose_versions_come_in_two_pages_is_read_to_its_last() {
    // the new API answers a page's versions newest first, a page at a time: this session's is on the second
    let board = Board::with(vec![agent("scene", "s-1", 41)]);
    let fake = Fake::new();
    fake.published_in_two_pages("s-1", "");
    fake.prints("s-1", &format!("{MESSAGE}\n"));
    let node = spacesheep(&fake, &board, on()).start().unwrap();

    let got = board.wait_posts(WITHIN, |p| !p.is_empty());
    assert_eq!(got.len(), 1, "{:?}\n{}", fake.calls(), node.log());
    assert_eq!(got[0]["channel_id"], 41);
    let want = [
        "versions list --space-id page-s-1 --json --limit=200",
        "versions list --space-id page-s-1 --json --limit=200 --after=c1",
    ];
    assert_eq!(version_reads(&fake), want, "the second page from the first's page.next, then no more");
}

/// Why a read that never reaches page-s-1's last page fails, with this cursor repeating.
fn stuck_on(cursor: &str) -> String {
    format!("couldn't read who published page page-s-1: the next page of its versions is the one just read ({cursor})")
}

#[test]
fn a_read_that_cant_reach_the_last_page_keeps_nothing_and_recovers_with_the_page_unchanged() {
    let board = Board::with(vec![agent("scene", "s-1", 41)]);
    let fake = Fake::new();
    fake.published_in_two_pages("s-1", "c1");
    fake.prints("s-1", &format!("{MESSAGE}\n"));
    let node = spacesheep(&fake, &board, on()).start().unwrap();

    assert!(wait(WITHIN, || node.log().contains(&stuck_on("c1"))), "{:?}\n{}", fake.calls(), node.log());
    assert_eq!(fake.listens("s-1"), 0, "part of a page's history isn't all of it: {:?}", fake.calls());
    assert!(board.posts().is_empty());

    // the cursor moves on, with `list` as it was: the page is still due, so the next read gets it all
    fake.older_page("s-1", "c1", "");
    let got = board.wait_posts(WITHIN, |p| !p.is_empty());
    assert_eq!(got.len(), 1, "{:?}\n{}", fake.calls(), node.log());
    assert_eq!(got[0]["channel_id"], 41);
}

#[test]
fn a_page_that_changed_and_cant_be_read_to_its_last_page_keeps_who_published_it() {
    let board = Board::with(vec![agent("scene", "s-1", 41)]);
    let fake = Fake::new();
    fake.published_in_two_pages("s-1", "");
    let node = spacesheep(&fake, &board, on()).start().unwrap();
    assert!(wait(WITHIN, || fake.listens("s-1") == 1), "{:?}\n{}", fake.calls(), node.log());

    std::thread::sleep(Duration::from_millis(1100)); // `updated_at` is to the second
    fake.published_in_two_pages("s-1", "c1");
    assert!(wait(WITHIN, || node.log().contains(&stuck_on("c1"))), "{:?}\n{}", fake.calls(), node.log());
    assert!(!node.log().contains("not listening for @scene"), "{}", node.log());

    fake.push("s-1", &format!("{MESSAGE}\n"));
    let got = board.wait_posts(WITHIN, |p| !p.is_empty());
    assert_eq!(got.len(), 1, "{}", node.log());
    assert_eq!(fake.listens("s-1"), 1, "the same listener all along: {:?}", fake.calls());
}

#[test]
fn versions_that_never_end_fail_the_read_at_the_calls_allowed() {
    let board = Board::with(vec![agent("scene", "s-1", 41)]);
    let fake = Fake::new();
    fake.published_in_two_pages("s-1", "c2");
    for n in 2..=60 {
        fake.older_page("s-1", &format!("c{n}"), &format!("c{}", n + 1));
    }
    let node = spacesheep(&fake, &board, on()).start().unwrap();

    let why = "couldn't read who published page page-s-1: its versions don't end within 50 calls";
    // 50 calls, each at least one 50 ms poll of the process
    let within = Duration::from_secs(30);
    assert!(wait(within, || node.log().contains(why)), "{} calls\n{}", version_reads(&fake).len(), node.log());
    assert_eq!(fake.listens("s-1"), 0, "{:?}", fake.calls());
}

#[test]
fn a_listener_that_ends_is_started_again() {
    let (fake, board) = (Fake::new(), Board::with(vec![agent("scene", "s-1", 41)]));
    fake.published("s-1");
    // its link expires, then the CLI fails, then a message comes
    fake.ends("s-1", 1, "{\"spacesheep_talk\":false,\"stopped\":\"listen link expired or revoked\"}\n", 0, "");
    fake.ends("s-1", 2, "", 1, "\n  ✗ fetch failed\n\n");
    fake.prints_on("s-1", 3, &format!("{MESSAGE}\n"));
    let node = spacesheep(&fake, &board, on()).start().unwrap();

    let got = board.wait_posts(WITHIN, |p| !p.is_empty());
    assert_eq!(got.len(), 1, "{:?}\n{}", fake.calls(), node.log());
    assert!(got[0]["text"].as_str().unwrap().contains("Can you make the header blue?"));
    assert_eq!(fake.listens("s-1"), 3, "{:?}", fake.calls());
    let log = node.log();
    assert!(log.contains("the listener for @scene ended (listen link expired or revoked)"), "{log}");
    assert!(log.contains("the listener for @scene ended (talk listen exited 1: fetch failed)"), "{log}");
    let health = node.call("health.check", json!({})).unwrap();
    assert_eq!(part(&health, "listeners")["state"], "STATE_OK", "listening again: {health}");
}

#[test]
fn a_listener_that_keeps_ending_waits_longer_each_time() {
    let (fake, board) = (Fake::new(), Board::with(vec![agent("scene", "s-1", 41)]));
    fake.published("s-1");
    // turned off for the account just after it was read as on: the CLI's own answer, pretty-printed, every time
    for run in 1..=20 {
        fake.ends(
            "s-1",
            run,
            "{\n  \"spacesheep_talk\": false,\n  \"stopped\": \"talk is off for this account\"\n}\n",
            0,
            "",
        );
    }
    let node = spacesheep(&fake, &board, on()).start().unwrap();
    assert!(wait(WITHIN, || fake.listens("s-1") >= 1), "{}", node.log());

    // 0.08 s, 0.17, 0.33, 0.67, 1.33, 2.67 …: about six runs in five seconds, not sixty
    std::thread::sleep(Duration::from_secs(5));
    let runs = fake.listens("s-1");
    assert!((4..=8).contains(&runs), "{runs} runs: {}", node.log());
    let health = node.call("health.check", json!({})).unwrap();
    let listeners = part(&health, "listeners");
    assert_eq!(listeners["state"], "STATE_FAILING", "{health}");
    assert_eq!(listeners["why"], "@scene: talk is off for this account", "{health}");
    assert!(board.posts().is_empty());
}

#[test]
fn talk_off_for_the_account_means_no_listeners() {
    let (fake, board) = (Fake::new(), Board::with(vec![agent("scene", "s-1", 41)]));
    fake.published("s-1");
    fake.prints("s-1", &format!("{MESSAGE}\n"));
    fake.talk(false);
    let node = spacesheep(&fake, &board, on()).start().unwrap();

    std::thread::sleep(Duration::from_secs(3)); // three looks' worth
    let calls = fake.calls();
    assert!(
        !calls.is_empty() && calls.iter().all(|c| c == "talk status" || c == "--version"),
        "only the switch is read: {calls:?}"
    );
    assert!(node.asked().iter().all(|(m, _)| m != "agents.sessions"), "{:?}", node.asked());
    assert!(board.posts().is_empty());
    let health = node.call("health.check", json!({})).unwrap();
    let account = part(&health, "account");
    assert_eq!(account["state"], "STATE_STOPPED", "{health}");
    let why = account["why"].as_str().unwrap();
    assert!(why.starts_with("Talk is off for the Spacesheep account, so a page's Session tab can't send"), "{why}");
    let listeners = part(&health, "listeners");
    assert_eq!(listeners["state"], "STATE_STOPPED", "{health}");
    assert!(listeners["why"].as_str().unwrap().starts_with("not listening: Talk is off"), "{health}");
    assert_eq!(node.events()["spacesheep.talk"]["on"], false);

    // turned on for the account: it listens within a few seconds; and off again: the listener stops
    fake.talk(true);
    assert_eq!(board.wait_posts(WITHIN, |p| !p.is_empty()).len(), 1, "{}", node.log());
    assert!(wait(WITHIN, || node.events()["spacesheep.talk"]["on"] == true));
    let pid = fake.pids("s-1")[0];
    fake.talk(false);
    assert!(wait(WITHIN, || !alive(pid)), "{}", node.log());
    assert!(wait(WITHIN, || node.events()["spacesheep.talk"]["on"] == false));
}

#[test]
fn npx_runs_the_cli_when_the_machine_has_no_spacesheep() {
    let (fake, board) = (Fake::npx(), Board::with(vec![agent("scene", "s-1", 41)]));
    fake.published("s-1");
    fake.prints("s-1", &format!("{MESSAGE}\n"));
    let node = spacesheep(&fake, &board, on()).start().unwrap();

    assert_eq!(board.wait_posts(WITHIN, |p| !p.is_empty()).len(), 1, "{}", node.log());
    let calls = fake.calls();
    assert!(calls.contains(&"-y spacesheep@latest talk listen --session s-1".to_string()), "{calls:?}");
    assert!(calls.contains(&"-y spacesheep@latest talk status".to_string()), "{calls:?}");
    assert!(calls.contains(&"-y spacesheep@latest spaces list --json --limit=200".to_string()), "{calls:?}");
}

#[test]
fn npxs_copy_runs_with_node_so_no_npm_exec_stays_under_each_listener() {
    let (fake, board) = (Fake::npx_with_copy(), Board::with(vec![agent("scene", "s-1", 41)]));
    fake.published("s-1");
    fake.prints("s-1", &format!("{MESSAGE}\n"));
    let node = spacesheep(&fake, &board, on()).start().unwrap();

    assert_eq!(board.wait_posts(WITHIN, |p| !p.is_empty()).len(), 1, "{}", node.log());
    let calls = fake.calls();
    assert_eq!(calls[0], "-y -p spacesheep@latest -c command -v spacesheep", "npx is asked first: {calls:?}");
    assert!(calls.contains(&"talk listen --session s-1".to_string()), "{calls:?}");
    assert!(calls.contains(&"talk status".to_string()), "{calls:?}");
    assert!(calls.contains(&"spaces list --json --limit=200".to_string()), "{calls:?}");
    assert!(!calls[1..].iter().any(|c| c.starts_with("-y ")), "nothing else through npx: {calls:?}");
    let copy = fake.dir.path().join(".bin/spacesheep");
    let line = format!(
        "running npx's spacesheep@latest at {}, run with {}",
        copy.display(),
        fake.dir.path().join("node").display()
    );
    assert!(node.log().contains(&line), "{}", node.log());

    // npm's cache cleaned: npx is asked again, and can't say, so the listener starts again through npx
    fake.copy_gone();
    std::thread::sleep(Duration::from_millis(1500)); // a tick
    let pid = fake.pids("s-1")[0];
    // SAFETY: the fake listener's own pid, from its pids file
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let again = "-y spacesheep@latest talk listen --session s-1".to_string();
    assert!(wait(WITHIN, || fake.calls().contains(&again)), "{:?}\n{}", fake.calls(), node.log());
    let asks = fake.calls().iter().filter(|c| c.starts_with("-y -p ")).count();
    assert_eq!(asks, 2, "asked once more when the copy went: {:?}", fake.calls());
    assert!(node.log().contains("npx didn't say where its spacesheep@latest is (npx exited 1: npm error could not determine executable to run): running it through npx"), "{}", node.log());
}

#[test]
fn messages_go_to_the_channel_of_the_agents_latest_run() {
    let (fake, board) = (Fake::new(), Board::with(vec![agent("scene", "s-1", 41)]));
    fake.published("s-1");
    fake.published("s-2");
    let node = spacesheep(&fake, &board, on()).start().unwrap();
    assert!(wait(WITHIN, || fake.pids("s-1").len() == 1), "{}", node.log());

    board.set_agents(vec![agent("scene", "s-1", 52)]);
    std::thread::sleep(Duration::from_millis(2500)); // a look or two
    fake.push("s-1", &format!("{MESSAGE}\n"));
    let got = board.wait_posts(WITHIN, |p| !p.is_empty());
    assert_eq!(got.len(), 1, "{}", node.log());
    assert_eq!(got[0]["channel_id"], 52);
    assert_eq!(fake.listens("s-1"), 1, "the same listener: {:?}", fake.calls());

    // a new session: its listener starts, and the old session's page is still listened on, as a finished agent's
    let old = fake.pids("s-1")[0];
    board.set_agents(vec![agent("scene", "s-2", 52)]);
    assert!(wait(WITHIN, || fake.listens("s-2") == 1), "{:?}\n{}", fake.calls(), node.log());
    std::thread::sleep(Duration::from_secs(2));
    assert!(alive(old) && fake.listens("s-1") == 1, "the same listener goes on: {:?}", fake.calls());
}

#[test]
fn a_pages_messages_stay_in_the_channel_it_was_published_from() {
    let (fake, board) = (Fake::new(), Board::with(vec![agent("scene", "s-1", 41)]));
    fake.published("s-1");
    let node = spacesheep(&fake, &board, on()).start().unwrap();
    let settled = "page page-s-1's messages go to channel 41, where it was published";
    assert!(wait(WITHIN * 2, || node.log().contains(settled)), "{}", node.log());

    // scene goes on to work in channel 52, in the same session: its page's messages stay in 41
    board.set_agents(vec![agent("scene", "s-1", 52)]);
    std::thread::sleep(Duration::from_millis(2500)); // a look or two
    let on_page = json!({"message": "is this still right?", "space_uuid": "page-s-1", "id": 7});
    fake.push("s-1", &format!("{on_page}\n"));
    let got = board.wait_messages(WITHIN, |p| !p.is_empty());
    assert_eq!(got.len(), 1, "{}", node.log());
    assert_eq!(got[0]["channel_id"], 41, "the page's own channel: {}", node.log());

    // a message whose page isn't known goes to scene's latest channel, as before
    fake.push("s-1", &format!("{MESSAGE}\n"));
    let got = board.wait_messages(WITHIN, |p| p.len() == 2);
    assert_eq!(got.len(), 2, "{}", node.log());
    assert_eq!(got[1]["channel_id"], 52);
}

/// A page's messages go to the channel its link was first posted in, as core says (EXT-150): scene's session publishes
/// it while its latest channel is 41, posts its link in 77, and works on in 52. The relay's own earlier post links the
/// page too and doesn't count. With no post linking it, or a node that can't ask core, they go where it was published.
#[test]
fn a_pages_messages_go_where_its_link_was_first_posted() {
    let (fake, board) = (Fake::new(), Board::with(vec![agent("scene", "s-1", 41)]));
    fake.published("s-1");
    let node = spacesheep(&fake, &board, on()).start().unwrap();
    let settled = "page page-s-1's messages go to channel 41, where it was published";
    assert!(wait(WITHIN * 2, || node.log().contains(settled)), "{}", node.log());
    board.set_agents(vec![agent("scene", "s-1", 52)]);
    std::thread::sleep(Duration::from_millis(2500)); // a look or two
    board.links(json!({"posts": [
        {"id": "post_5", "channel_id": 41, "author": {"id": "mem_9", "handle": "spacesheep"}},
        {"id": "post_6", "channel_id": 77, "author": {"id": "mem_2", "handle": "scene"}},
        {"id": "post_8", "channel_id": 52, "author": {"id": "mem_2", "handle": "scene"}}]}));
    let url = "https://spacesheep.dev/space/page-s-1";
    let on_page = |n: i64| format!("{}\n", json!({"message": format!("note {n}"), "space_url": url, "id": n}));
    fake.push("s-1", &on_page(7));
    let got = board.wait_messages(WITHIN, |p| !p.is_empty());
    assert_eq!(got.len(), 1, "{}", node.log());
    assert_eq!(got[0]["channel_id"], 77, "where its link was first posted: {}", node.log());
    assert!(node.log().contains("posting it in channel 77, where the page's link was first posted"), "{}", node.log());
    let asked: Vec<Value> =
        board.core_calls().into_iter().filter(|c| c["path"] == "/v1/node/ext/posts?limit=50").collect();
    assert_eq!(asked.len(), 1, "{:?}", board.core_calls());
    assert_eq!(asked[0]["method"], "GET");
    // both of the page's links, its /space/ one and its short one from its name, as a list (a path can't repeat a key)
    assert_eq!(asked[0]["query"]["link"], json!([url, "https://spacesheep.dev/@james/a-page"]));

    // no post links it: where it was published
    board.links(json!({"posts": []}));
    fake.push("s-1", &on_page(8));
    let got = board.wait_messages(WITHIN, |p| p.len() == 2);
    assert_eq!(got.get(1).map(|p| p["channel_id"].clone()), Some(json!(41)), "{}", node.log());
    assert!(node.log().contains("no post links page page-s-1"), "{}", node.log());

    // a node from before EXT-151 refuses the call: the same
    *board.linked.lock().unwrap() = None;
    fake.push("s-1", &on_page(9));
    let got = board.wait_messages(WITHIN, |p| p.len() == 3);
    assert_eq!(got.get(2).map(|p| p["channel_id"].clone()), Some(json!(41)), "{}", node.log());
    assert!(node.log().contains("couldn't ask core where page page-s-1's link was posted"), "{}", node.log());
}

#[test]
fn a_finished_agents_page_reaches_the_agents_it_calls_else_whoever_despawned_or_spawned_it() {
    let board = Board::with(vec![agent("docrules", "s-d", 41), agent("editor", "s-e", 50)]);
    let fake = Fake::new();
    fake.published("s-d");
    let node = spacesheep(&fake, &board, on()).start().unwrap();
    assert!(wait(WITHIN, || fake.pids("s-d").len() == 1), "{}", node.log());

    // docrules is despawned: the node stops listing it, and its page is still listened on, as remembered
    board.set_agents(vec![agent("editor", "s-e", 50)]);
    assert!(wait(WITHIN, || node.log().contains("listening on @docrules's page (finished)")), "{}", node.log());
    let message = json!({"message": "@pm.editor fix the table", "asked_in": "a comment on the page"});
    fake.push("s-d", &format!("{message}\n"));
    let got = board.wait_posts(WITHIN, |p| !p.is_empty());
    assert_eq!(got.len(), 1, "{}", node.log());
    assert_eq!(got[0]["channel_id"], 41, "the page's own channel, remembered");
    let text = got[0]["text"].as_str().unwrap();
    let header = "@editor\n\n";
    assert!(text.starts_with(header), "{text}");
    assert_eq!(mentioned(text), ["editor"], "{text}");

    // calling nobody, or only docrules: passed on in the page's channel (EXT-214), to the agent that despawned it,
    // else the agent that spawned it, else the person who despawned or spawned it, else nobody by name; never a
    // robot, nor docrules; and the page says where it went
    let by = |h: &str, kind: &str| json!({"handle": h, "kind": kind});
    let cases = [
        (json!({"spawned_by": by("patchbay", "agent"), "despawned_by": by("loupe", "agent")}), Some("loupe")),
        (json!({"spawned_by": by("patchbay", "agent"), "despawned_by": by("ana", "human")}), Some("patchbay")),
        (json!({"spawned_by": by("ana", "human"), "despawned_by": by("ben", "human")}), Some("ben")),
        (json!({"spawned_by": by("ana", "human"), "despawned_by": by("board", "robot")}), Some("ana")),
        (json!({"spawned_by": by("docrules", "agent"), "despawned_by": by("board", "robot")}), None),
    ];
    for (n, (member, taker)) in cases.into_iter().enumerate() {
        *board.member.lock().unwrap() = Some(member);
        let words = if n % 2 == 0 { "@pm.docrules hello" } else { "make the table wider" };
        fake.push("s-d", &format!("{}\n", json!({"message": words, "id": 30 + n})));
        let got = board.wait_posts(WITHIN, |p| p.len() == n + 2);
        assert_eq!(got.len(), n + 2, "{}", node.log());
        assert_eq!(got[n + 1]["channel_id"], 41, "the page's own channel");
        let text = got[n + 1]["text"].as_str().unwrap();
        let start = taker.map(|t| format!("@{t} ")).unwrap_or_default();
        assert!(text.starts_with(&format!("{start}`@docrules` has finished")), "{text}");
        assert!(text.ends_with(&format!("```\n{words}\n```")), "the comment, quoted: {text}");
        let context = got[n + 1]["blocks"][0]["text"]["markdown"].as_str().unwrap();
        assert!(context.contains("`@docrules`'s page") && context.contains("--session s-d"), "{context}");
        assert_eq!(mentioned(&format!("{text}\n{context}")), Vec::from_iter(taker), "{text}");
        let to = taker.map(|t| format!("@{t} in ")).unwrap_or_default();
        let reply = format!("talk reply --session s-d @docrules has finished; I've passed this to {to}the page's");
        assert!(wait(WITHIN, || fake.calls().iter().any(|c| c.starts_with(&reply))), "{:?}", fake.calls());
    }
    let asked: Vec<Value> = board.core_calls().into_iter().filter(|c| c["method"] == "GET").collect();
    assert!(asked.iter().any(|c| c["path"] == "/v1/node/ext/members/docrules"), "{asked:?}");

    // a node or core from before it: posted, mentioning nobody
    *board.member.lock().unwrap() = None;
    fake.push("s-d", &format!("{}\n", json!({"message": "anyone?"})));
    let got = board.wait_posts(WITHIN, |p| p.len() == 7);
    let text = got.get(6).and_then(|p| p["text"].as_str()).unwrap_or_default();
    assert!(text.starts_with("`@docrules` has finished"), "{got:?}");
    assert!(mentioned(text).is_empty(), "{text}");
    assert!(node.log().contains("core couldn't say who spawned or despawned @docrules (404)"), "{}", node.log());
}

#[test]
fn a_restart_keeps_the_finished_agents_it_remembers() {
    // agents.json from a run before: docrules once had s-d here, and is gone now
    let state = tempfile::tempdir().unwrap();
    let dir = state.path().join("extensions").join("spacesheep");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("agents.json"), json!({"s-d": {"handle": "docrules", "thread": 41}}).to_string()).unwrap();
    let (fake, board) = (Fake::new(), Board::with(vec![agent("editor", "s-e", 50)]));
    fake.published("s-d");
    let node = spacesheep(&fake, &board, on()).state_dir(state.path()).start().unwrap();

    // the first looks come before the pages are read: they mustn't forget s-d
    assert!(wait(WITHIN, || node.log().contains("listening on @docrules's page (finished)")), "{}", node.log());
    let kept = std::fs::read_to_string(dir.join("agents.json")).unwrap();
    assert!(kept.contains("s-d"), "{kept}");
}

#[test]
fn the_reply_names_the_message_it_answers_once_the_cli_can() {
    // EXT-73: Spacesheep answers a session's newest message, so with comments waiting on two pages a reply that names
    // none lands under the other one. A CLI with `talk reply --to` says which.
    for named in [false, true] {
        let board = Board::with(vec![agent("scene", "s-1", 41)]);
        let fake = Fake::new();
        if named {
            fake.answers_named();
        }
        fake.published("s-1");
        let node = spacesheep(&fake, &board, on()).start().unwrap();
        assert!(wait(WITHIN, || fake.calls().iter().any(|c| c == "--help")), "{}", node.log());
        assert!(wait(WITHIN, || fake.listens("s-1") == 1), "{}", node.log());
        fake.push("s-1", &format!("{}\n", json!({"message": "make it blue", "id": 19})));
        let got = board.wait_posts(WITHIN, |p| !p.is_empty());
        let text = got[0]["blocks"][0]["text"]["markdown"].as_str().unwrap();
        let line = if named { "talk reply --session s-1 --to 19 \"…\"" } else { "talk reply --session s-1 \"…\"" };
        assert!(text.ends_with(&format!("`spacesheep {line}`")), "named {named}: {text}");
        if named {
            // and the extension's own answer on a finished agent's page names its message too
            board.set_agents(vec![]);
            assert!(wait(WITHIN, || node.log().contains("listening on @scene's page (finished)")), "{}", node.log());
            fake.push("s-1", &format!("{}\n", json!({"message": "hello", "id": 20})));
            let reply = "talk reply --session s-1 --to 20 @scene has finished";
            assert!(wait(WITHIN, || fake.calls().iter().any(|c| c.starts_with(reply))), "{:?}", fake.calls());
        }
    }
}

#[test]
fn a_message_sent_again_says_so() {
    // EXT-80: a new listener gets back the messages no `talk reply` answered, which may have been answered another way
    let board = Board::with(vec![agent("scene", "s-1", 41)]);
    let fake = Fake::new();
    fake.published("s-1");
    let node = spacesheep(&fake, &board, on()).start().unwrap();
    assert!(wait(WITHIN, || fake.listens("s-1") == 1), "{}", node.log());
    let first = json!({"message": "first time", "id": 7});
    let again = json!({"message": "again", "id": 6, "redelivered": true});
    fake.push("s-1", &format!("{first}\n{again}\n"));
    let got = board.wait_posts(WITHIN, |p| p.len() >= 2);
    let texts: Vec<&str> = got.iter().map(|p| p["blocks"][0]["text"]["markdown"].as_str().unwrap()).collect();
    assert_eq!(texts.len(), 2, "{}", node.log());
    assert!(!texts[0].contains("Sent again"), "{}", texts[0]);
    assert!(texts[1].contains("Sent again: no `talk reply` has answered it yet."), "{}", texts[1]);
    // this CLI's reply can't name the message, so it would answer the newest one waiting
    assert!(texts[1].contains("and it's the only message waiting,"), "{}", texts[1]);
}

#[test]
fn a_page_pushed_out_of_the_latest_list_still_reaches_its_agent() {
    // `list` is the account's latest 50: a burst of other pages (core's docs job, 48 in a minute) pushes one out
    let board = Board::with(vec![agent("scene", "s-1", 41), agent("busy", "s-2", 42)]);
    let fake = Fake::new();
    fake.published("s-1");
    fake.published("s-2");
    let node = spacesheep(&fake, &board, on()).start().unwrap();
    assert!(wait(WITHIN, || fake.listens("s-1") == 1 && fake.listens("s-2") == 1), "{}", node.log());

    fake.listed_only(&["s-2"]);
    let lists = || fake.calls().iter().filter(|c| *c == "spaces list --json --limit=200").count();
    let before = lists();
    assert!(wait(WITHIN, || lists() >= before + 2), "two more reads of the pages: {}", node.log());
    assert!(!node.log().contains("not listening for @scene"), "{}", node.log());

    fake.push("s-1", &format!("{MESSAGE}\n"));
    let got = board.wait_posts(WITHIN, |p| !p.is_empty());
    assert_eq!(got.len(), 1, "{}", node.log());
    assert_eq!(got[0]["channel_id"], 41);
    assert_eq!(fake.listens("s-1"), 1, "the same listener all along: {:?}", fake.calls());
}

#[test]
fn pages_no_agent_here_ever_had_are_left_to_their_own_node() {
    // every node reads the account's pages: s-nixos is an agent alive on another node, s-james James's own session
    let (fake, board) = (Fake::new(), Board::with(vec![agent("editor", "s-e", 50)]));
    fake.published("s-nixos");
    fake.published("s-james");
    fake.prints("s-nixos", &format!("{}\n", json!({"text": "@pm.editor look at this"})));
    let node = spacesheep(&fake, &board, on()).start().unwrap();

    assert!(
        wait(WITHIN, || fake.calls().iter().any(|c| c.starts_with("versions list --space-id page-s-james"))),
        "{}",
        node.log()
    );
    std::thread::sleep(Duration::from_secs(3)); // looks after the pages were read
    assert_eq!((fake.listens("s-nixos"), fake.listens("s-james")), (0, 0), "{:?}", fake.calls());
    assert!(board.posts().is_empty());
    assert!(!fake.calls().iter().any(|c| c.starts_with("talk reply")), "no 'has finished' on pages that aren't ours");
}

#[test]
fn stopping_the_extension_stops_its_listeners_and_a_restart_stops_any_left_behind() {
    let (fake, board) = (Fake::new(), Board::with(vec![agent("scene", "s-1", 41)]));
    fake.published("s-1");
    let node = spacesheep(&fake, &board, on()).start().unwrap();
    assert!(wait(WITHIN, || fake.pids("s-1").len() == 1), "{}", node.log());
    let pid = fake.pids("s-1")[0];
    node.stop();
    assert!(wait(WITHIN, || !alive(pid)), "shutdown stops it");

    // one left from a run that crashed: in its state folder, and still listening
    let state = tempfile::tempdir().unwrap();
    let mut left = std::process::Command::new(fake.dir.path().join("spacesheep"));
    std::os::unix::process::CommandExt::process_group(left.args(["talk", "listen", "--session", "s-9"]), 0);
    let mut left = left.stdout(std::process::Stdio::null()).spawn().unwrap();
    let dir = state.path().join("extensions").join("spacesheep");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("listeners.json"), json!({"s-9": left.id()}).to_string()).unwrap();
    let board = Board::default();
    let node = spacesheep(&fake, &board, on()).state_dir(state.path()).start().unwrap();
    assert!(wait(WITHIN, || matches!(left.try_wait(), Ok(Some(_)))), "{}", node.log());
    assert!(node.log().contains(&format!("stopped a listener left from before, for session s-9 (pid {})", left.id())));
}

#[test]
fn a_page_discovered_after_its_publishing_session_ends_still_reaches_the_current_agent() {
    let fake = Fake::new();
    let board = Board::with(vec![agent("scene", "s-publisher", 41)]);
    let state = tempfile::tempdir().unwrap();
    let node = spacesheep(&fake, &board, on()).state_dir(state.path()).start().unwrap();
    let remembered = state.path().join("extensions/spacesheep/agents.json");
    assert!(
        wait(WITHIN, || std::fs::read_to_string(&remembered).is_ok_and(|s| s.contains("s-publisher"))),
        "{}",
        node.log()
    );
    board.set_agents(vec![agent("scene", "s-next", 42)]);
    assert!(
        wait(WITHIN, || std::fs::read_to_string(&remembered).is_ok_and(|s| s.contains("s-next"))),
        "{}",
        node.log()
    );
    // Discovery completes after the node has already reported the publisher's next session.
    fake.prints("s-publisher", "{\"id\":19,\"message\":\"Please update this page\"}\n");
    fake.published("s-publisher");
    let posts = board.wait_posts(WITHIN, |p| !p.is_empty());
    assert_eq!(posts.len(), 1, "{}", node.log());
    assert_eq!(posts[0]["channel_id"], 42);
    assert!(posts[0]["text"].as_str().unwrap().starts_with("@scene"));
}

fn calls_starting(fake: &Fake, word: &str) -> Vec<String> {
    fake.calls().into_iter().filter(|c| c.starts_with(word) && !c.ends_with("--help")).collect()
}

#[test]
fn the_spaces_of_an_account_are_read_to_the_last_page_and_each_pages_versions_with_versions_list() {
    // the account has more pages than one answer holds: this session's is on the second (EXT-141)
    let board = Board::with(vec![agent("scene", "s-1", 41)]);
    let fake = Fake::new();
    fake.spaces_page("", &["page-other"], "c1");
    fake.spaces_page("c1", &["page-s-1"], "");
    fake.versions_of("page-other", "s-other");
    fake.versions_of("page-s-1", "s-1");
    fake.prints("s-1", &format!("{MESSAGE}\n"));
    let node = spacesheep(&fake, &board, on()).start().unwrap();

    let got = board.wait_posts(WITHIN, |p| !p.is_empty());
    assert_eq!(got.len(), 1, "{:?}\n{}", fake.calls(), node.log());
    assert_eq!(got[0]["channel_id"], 41);
    assert_eq!(
        calls_starting(&fake, "spaces "),
        ["spaces list --json --limit=200", "spaces list --json --limit=200 --after=c1"],
        "the second page from the first's page.next, then no more"
    );
    assert!(calls_starting(&fake, "list ").is_empty(), "today's list isn't run: {:?}", fake.calls());
    assert_eq!(
        calls_starting(&fake, "versions "),
        [
            "versions list --space-id page-other --json --limit=200",
            "versions list --space-id page-s-1 --json --limit=200"
        ]
    );
}

#[test]
fn a_spaces_list_that_fails_is_said_with_its_error_info_and_reads_no_versions() {
    let board = Board::with(vec![agent("scene", "s-1", 41)]);
    let fake = Fake::new();
    fake.spaces_refuse(r#"{"code":"unauthenticated","message":"that key is not accepted","violations":[]}"#);
    fake.prints("s-1", &format!("{MESSAGE}\n"));
    let node = spacesheep(&fake, &board, on()).start().unwrap();

    let said = "`spacesheep spaces list` failed: unauthenticated: that key is not accepted";
    assert!(wait(WITHIN, || node.log().contains(said)), "{:?}\n{}", fake.calls(), node.log());
    assert!(calls_starting(&fake, "list ").is_empty(), "no fallback after a refusal: {:?}", fake.calls());
    assert!(calls_starting(&fake, "versions ").is_empty(), "{:?}", fake.calls());
    assert_eq!(fake.listens("s-1"), 0);
}

#[test]
fn a_spaces_answer_that_is_not_the_canonical_shape_or_has_a_malformed_cursor_fails_the_read() {
    for (name, body) in
        [("a bare array", "[]".to_string()), ("page.next 7", r#"{"spaces": [], "page": {"next": 7}}"#.into())]
    {
        let board = Board::with(vec![agent("scene", "s-1", 41)]);
        let fake = Fake::new();
        std::fs::write(fake.dir.path().join("spaces.json"), body).unwrap();
        let node = spacesheep(&fake, &board, on()).start().unwrap();
        assert!(
            wait(WITHIN, || node.log().contains("`spacesheep spaces list` said")),
            "{name}: {:?}\n{}",
            fake.calls(),
            node.log()
        );
        assert!(calls_starting(&fake, "versions ").is_empty(), "{name}: {:?}", fake.calls());
    }
}

#[test]
fn a_versions_call_that_fails_is_said_with_its_error_info_and_the_old_command_is_not_run() {
    // a 401, a 500 or an answer that doesn't parse is the read's error: no `versions <space>` is run in its place
    let board = Board::with(vec![agent("scene", "s-1", 41)]);
    let fake = Fake::new();
    fake.published("s-1");
    fake.versions_refuse(r#"{"code":"unauthenticated","message":"that key is not accepted","violations":[]}"#);
    fake.prints("s-1", &format!("{MESSAGE}\n"));
    let node = spacesheep(&fake, &board, on()).start().unwrap();

    let said = "couldn't read who published page page-s-1: unauthenticated: that key is not accepted";
    assert!(wait(WITHIN, || node.log().contains(said)), "{:?}\n{}", fake.calls(), node.log());
    assert!(calls_starting(&fake, "versions page").is_empty(), "no fallback after a refusal: {:?}", fake.calls());
    assert_eq!(fake.listens("s-1"), 0);
}

#[test]
fn a_malformed_versions_cursor_fails_the_read_and_never_ends_the_history() {
    // `page.next: 123` is no last page: the sessions of part of the history would be kept as all of it
    let board = Board::with(vec![agent("scene", "s-1", 41)]);
    let fake = Fake::new();
    fake.published_in_two_pages("s-1", "");
    let at = format!("{}Z", spacesheep::pages::iso(spacesheep::words::now() as i64));
    let bad =
        json!({"versions": [{"id": "c2", "created_at": at, "client": {"session_id": "s-1"}}], "page": {"next": 123}});
    std::fs::write(fake.dir.path().join("versions.page-s-1.json"), bad.to_string()).unwrap();
    let node = spacesheep(&fake, &board, on()).start().unwrap();

    let why = "couldn't read who published page page-s-1: `spacesheep versions` said";
    assert!(wait(WITHIN, || node.log().contains(why)), "{:?}\n{}", fake.calls(), node.log());
    assert_eq!(fake.listens("s-1"), 0, "{:?}", fake.calls());
}

#[test]
fn the_run_that_takes_a_pages_message_shows_its_steps_on_the_page() {
    let (fake, board) = (Fake::new(), Board::with(vec![agent("scene", "s-1", 41)]));
    fake.published("s-1");
    let node = spacesheep(&fake, &board, on()).start().unwrap();
    let run = |id: &str, state: &str, activity: &str| {
        let params = json!({"agent": {"name": "scene"}, "sessionId": "s-1", "run": {"id": id}, "state": state,
                            "activity": activity});
        node.call("agent.run", params).unwrap();
    };
    let steps = || -> Vec<String> { fake.calls().into_iter().filter(|c| c.starts_with("talk-steps create")).collect() };

    // a run going as the message comes isn't the one that takes it
    run("run_1", "STATE_WORKING", "Before");
    assert!(wait(WITHIN, || fake.listens("s-1") >= 1), "{}", node.log());
    fake.push("s-1", "{\"text\": \"make it blue\", \"id\": 7}\n");
    board.wait_posts(WITHIN, |p| !p.is_empty());
    run("run_1", "STATE_ENDED", "");
    run("run_2", "STATE_WORKING", "Editing header.css");
    assert!(wait(WITHIN, || !steps().is_empty()), "{}", node.log());
    run("run_2", "STATE_ENDED", "");
    assert!(wait(WITHIN, || steps().len() >= 2), "{}", node.log());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        steps(),
        [
            "talk-steps create --session s-1 --text Editing header.css --reply-to 7",
            "talk-steps create --session s-1 --done --reply-to 7"
        ]
    );
}

#[test]
fn a_pages_messages_are_one_table_post_edited_with_a_row_each_and_a_reply_each_that_wakes() {
    // EXT-231: a table post for the page, then each message a reply in its thread (an edit wakes nobody), and the
    // table edited to hold a row for each, the newest first, three shown then pages of ten
    let (fake, board) = (Fake::new(), Board::with(vec![agent("scene", "s-1", 41)]));
    fake.published("s-1");
    let said = |words: &str, id: i64| json!({"message": words, "space_uuid": "pg-1", "id": id}).to_string() + "\n";
    fake.prints("s-1", &said("make the candle light\nmore realistic", 7));
    let node = spacesheep(&fake, &board, on()).start().unwrap();
    assert!(wait(WITHIN, || board.updates().len() == 1), "{}", node.log());
    fake.push("s-1", &said("and the curtains", 8));
    assert!(wait(WITHIN, || board.updates().len() == 2), "{}", node.log());

    let posts = board.posts();
    assert_eq!(posts.len(), 3, "a table, then a reply for each: {posts:?}");
    assert_eq!(
        (posts[0]["in_thread"].clone(), posts[0]["text"].as_str().unwrap()),
        (Value::Null, "1 message from a Spacesheep page")
    );
    assert!(mentioned(posts[0]["text"].as_str().unwrap()).is_empty(), "the table mentions nobody");
    for reply in &posts[1..] {
        assert_eq!(reply["in_thread"], "post_1001");
        assert_eq!(mentioned(reply["text"].as_str().unwrap()), ["scene"], "each reply wakes its agent");
    }
    let last = board.updates().pop().unwrap();
    assert_eq!(
        (last["post"].as_str(), last["text"].as_str()),
        (Some("post_1001"), Some("2 messages from a Spacesheep page"))
    );
    let list = &last["blocks"][0]["list"];
    assert_eq!((list["limit"].clone(), list["page"].clone()), (json!(3), json!(10)));
    let rows: Vec<_> =
        list["items"].as_array().unwrap().iter().map(|i| (i["title"].clone(), i["link"].clone())).collect();
    assert_eq!(
        rows,
        [
            (json!("and the curtains"), json!("pointman://channel/41?post=post_1003")),
            (json!("make the candle light"), json!("pointman://channel/41?post=post_1002")),
        ]
    );
}
