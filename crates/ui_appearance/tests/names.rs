use ui_appearance::short_model_name;

#[test]
fn a_maker_named_twice_is_named_once() {
    let cases = [
        (
            "DeepSeek: DeepSeek V4.1 Flash 1214",
            "DeepSeek V4.1 Flash 1214",
        ),
        (
            "DeepSeek: DeepSeek V4.1 Flash 1214 (TEE)",
            "DeepSeek V4.1 Flash 1214 (TEE)",
        ),
        ("NVIDIA: Nvidia Nemotron", "Nvidia Nemotron"),
    ];
    for (name, short) in cases {
        assert_eq!(short_model_name(name), short);
    }
}

#[test]
fn any_other_name_stays_as_it_is() {
    let names = [
        "Google: Nano Banana 2 Lite (Gemini 3.1 Flash Lite Image) (batch)",
        "Mistral: Mistralite",
        "Écu: Éc",
        "Opus 5.6",
        ": Large",
        "",
    ];
    for name in names {
        assert_eq!(short_model_name(name), name);
    }
}
