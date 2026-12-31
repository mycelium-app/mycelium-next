#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;

use runtime_protocol::{id::ModelId, mcp::Secret, settings::ApiFormat};
use runtime_proxy::messages::{
    Asked, Caller, Question,
    git::{self, Answer, Request, Session},
};

#[test]
fn a_question_is_read_as_what_it_was() {
    let caller = Caller::Pass("made-up".to_owned());
    let questions = [
        Asked::Model(Question {
            caller: caller.clone(),
            format: ApiFormat::OpenaiResponses,
            models: BTreeSet::from([ModelId::new("small")]),
        }),
        Asked::Git(git::Question {
            caller,
            session: Session("1".to_owned()),
            repository: "https://git.example.com/sam/harvest".to_owned(),
            request: Request::ListForFetch,
            allowed: false,
        }),
    ];
    for question in questions {
        let line = serde_json::to_string(&question).unwrap();
        assert_eq!(serde_json::from_str::<Asked>(&line).unwrap(), question);
    }
}

#[test]
fn printing_an_answer_hides_the_login() {
    let answer = Answer::Call {
        login: Some(Secret::new("made-up-token")),
        without_login: None,
    };
    assert!(!format!("{answer:?}").contains("made-up-token"));
}
