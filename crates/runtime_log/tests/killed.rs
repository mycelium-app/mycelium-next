mod support;

use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
};

use runtime_log::Log;
use runtime_protocol::id::{ChatId, Term};
use support::*;

const DATABASE: &str = "RUNTIME_LOG_TEST_DATABASE";
const CHAT: &str = "RUNTIME_LOG_TEST_CHAT";
const REPORT: &str = "saved up to ";

#[test]
fn writes_until_killed_when_started_by_the_other_test() {
    let (Ok(database), Ok(chat)) = (std::env::var(DATABASE), std::env::var(CHAT)) else {
        return;
    };
    let chat: ChatId = chat.parse().unwrap();
    let log = Log::open(database).unwrap();
    loop {
        let entries = log
            .append(
                chat,
                Term::FIRST,
                NOW,
                &vec![text_chunk("streamed"); 7],
                None,
            )
            .unwrap();
        println!("\n{REPORT}{}", entries[6].position.0);
    }
}

#[test]
fn what_append_returned_survives_kill_9_and_batches_stay_whole() {
    let test = TestLog::open(tempfile::tempdir().unwrap());
    let chat = test.new_chat();
    let folder = test.close();
    let mut writer = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "writes_until_killed_when_started_by_the_other_test",
            "--nocapture",
        ])
        .env(DATABASE, folder.path().join("log.db"))
        .env(CHAT, chat.to_string())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reports = BufReader::new(writer.stdout.take().unwrap())
        .lines()
        .map(Result::unwrap)
        .filter_map(|line| line.strip_prefix(REPORT)?.parse::<u64>().ok());
    reports.nth(20).unwrap();
    writer.kill().unwrap();
    writer.wait().unwrap();
    let last_report = reports.last().unwrap_or(1 + 21 * 7);

    let test = TestLog::open(folder);

    let entries = test.read_all(chat);
    let newest = entries.last().unwrap().position.0;
    assert!(newest >= last_report, "{newest} is before {last_report}");
    assert_eq!((newest - 1) % 7, 0);
    assert!(entries.iter().map(|entry| entry.position.0).eq(1..=newest));
    assert_eq!(test.state(chat).newest.position.0, newest);
}
