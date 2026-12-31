use runtime_protocol::git::GitRef;
use runtime_proxy::messages::git::{Ended, Files, Request};
use serde_json::{Value, json};

use crate::support::{Internet, Machine, TOKEN, basic};

const BATCH: &str = "git.example.com/studio/harbour.git/info/lfs/objects/batch";

fn file() -> String {
    let id = "a1".repeat(32);

    format!("git.example.com/studio/harbour.git/gitlab-lfs/objects/{id}/12")
}

fn search(operation: &str) -> String {
    let files =
        [("a1", 12), ("b2", 30)].map(|(id, size)| json!({ "oid": id.repeat(32), "size": size }));

    let reference = json!({ "name": "refs/heads/main" });

    json!({ "operation": operation, "objects": files, "ref": reference }).to_string()
}

#[tokio::test]
async fn files_are_sent_with_the_login_which_git_lfs_never_sees() {
    let internet = Internet::start().await;
    let atlas = Machine::control_plane(&internet).await;
    let orion = Machine::worker(&internet, &atlas).await;
    let found = json!({ "objects": [{ "oid": "a1".repeat(32), "actions": { "upload": {
        "href": format!("https://{}", file()),
        "header": { "Authorization": basic(), "Content-Type": "application/octet-stream" },
    } } }] });
    internet.say(BATCH, 200, &[], &found.to_string());
    internet.say(&file(), 200, &[], "");
    let client = orion.client();
    let reply = client
        .post(format!("https://{BATCH}"))
        .body(search("upload"))
        .send()
        .await
        .unwrap();
    let text = reply.text().await.unwrap();
    assert!(!text.contains(TOKEN) && !text.contains(&basic()));
    let found: Value = serde_json::from_str(&text).unwrap();
    let upload = &found["objects"][0]["actions"]["upload"];
    assert_eq!(upload["href"], format!("https://{}", file()));
    let kind = json!({ "Content-Type": "application/octet-stream" });
    assert_eq!(upload["header"], kind);

    // Git LFS opens another connection for each file.
    let sent = orion.client().put(format!("https://{}", file()));
    assert_eq!(
        sent.body("twelve bytes").send().await.unwrap().status(),
        200
    );
    let calls = internet.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|call| call.login == Some(basic())));

    let asked = orion.asked();
    let files = |count, bytes, reference| Request::UploadFiles {
        files: Files { count, bytes },
        reference,
    };
    let main = Some(GitRef::Branch("main".to_owned()));
    assert_eq!(asked[0].request, files(2, Some(42), main));
    assert_eq!(asked[1].request, files(1, Some(12), None));
    assert_eq!((asked[0].allowed, asked[1].allowed), (false, true));
    assert_eq!(asked[0].session, asked[1].session);
    assert_eq!(atlas.asked()[1].session, asked[1].session);
}

#[tokio::test]
async fn an_answer_that_would_tell_the_login_or_skip_encryption_is_refused() {
    let internet = Internet::start().await;
    let mut orion = Machine::control_plane(&internet).await;
    let action = |action: Value| json!({ "objects": [{ "actions": { "download": action } }] });
    let answers = [
        action(json!({ "href": format!("https://files.example.org/?token={TOKEN}") })),
        action(json!({ "href": format!("http://{}", file()) })),
    ];
    for (index, answer) in answers.iter().enumerate() {
        let address = BATCH.replace("harbour", &format!("harbour{index}"));
        internet.say(&address, 200, &[], &answer.to_string());
        let reply = orion
            .client()
            .post(format!("https://{address}"))
            .body(search("download"))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), 502);
        assert!(!reply.text().await.unwrap().contains(TOKEN));
        assert_eq!(orion.ended.recv().await, Some(Ended::Succeeded));
    }
}

#[tokio::test]
async fn an_error_of_the_git_server_is_shown_without_the_login() {
    let internet = Internet::start().await;
    let orion = Machine::control_plane(&internet).await;
    let list = "info/refs?service=git-upload-pack";
    let kind = [("content-type", "text/plain")];
    let echo = format!("your token {TOKEN} may not do this");
    internet.say(
        &format!("git.example.com/a/b/{list}"),
        403,
        &kind,
        "Blocked by studio",
    );
    internet.say(&format!("git.example.com/a/c/{list}"), 403, &kind, &echo);
    let ask = async |name: &str| {
        let address = format!("https://git.example.com/a/{name}/{list}");
        let reply = orion.client().get(address).send().await.unwrap();
        assert_eq!(reply.status(), 403);

        reply.text().await.unwrap()
    };
    assert_eq!(ask("b").await, "Blocked by studio\n");
    assert_eq!(ask("c").await, "The Git server answered with status 403\n");
}
