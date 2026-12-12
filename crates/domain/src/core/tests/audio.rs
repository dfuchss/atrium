use super::*;

fn audio_mutes(effects: &[Effect]) -> Vec<(Uuid, bool)> {
    effects_of!(effects, Effect::SetAudioMuted { account, muted } => (*account, *muted))
}

fn capture(core: &mut Core, n: u128, active: bool) -> Vec<Effect> {
    window_capture(core, n, None, active)
}

fn window_capture(core: &mut Core, n: u128, window: Option<&str>, active: bool) -> Vec<Effect> {
    core.handle(Input::CaptureChanged {
        account: id(n),
        window: window.map(String::from),
        active,
    })
}

fn set_dnd(core: &mut Core, enabled: bool) -> Vec<Effect> {
    core.handle(Input::Ui(UiCommand::SetDnd { enabled }))
}

#[test]
fn created_views_are_muted_only_while_dnd_is_on() {
    let (_, effects) = started(vec![account(1, "slack", "A"), account(2, "slack", "B")]);
    assert!(audio_mutes(&effects).is_empty(), "views start unmuted");
    let mut persisted = Persisted {
        accounts: vec![account(1, "slack", "A")],
        ..Persisted::default()
    };
    persisted.settings.app.dnd = true;
    let mut core = Core::new(
        Catalog::builtin(),
        persisted,
        Box::new(Uuid::nil),
        UA_PLATFORM.into(),
    );
    let effects = core.handle(STARTED);
    let create = effects
        .iter()
        .position(|effect| matches!(effect, Effect::CreateView { .. }))
        .expect("view created");
    assert_eq!(audio_mutes(&effects[create..]), vec![(id(1), true)]);
}

#[test]
fn dnd_mutes_and_unmutes_the_loaded_views() {
    let mut disabled = account(3, "slack", "C");
    disabled.settings.enabled = false;
    let (mut core, _) = started(vec![
        account(1, "slack", "A"),
        account(2, "slack", "B"),
        disabled,
    ]);
    core.handle(Input::Ui(UiCommand::Hibernate { account: id(2) }));
    let effects = set_dnd(&mut core, true);
    assert_eq!(audio_mutes(&effects), vec![(id(1), true)]);
    let effects = set_dnd(&mut core, true);
    assert!(audio_mutes(&effects).is_empty(), "unchanged -> nothing");
    let effects = core.handle(Input::Ui(UiCommand::Select { account: id(2) }));
    assert_eq!(audio_mutes(&effects), vec![(id(2), true)], "woken muted");
    let effects = core.handle(Input::Menu(MenuAction::ToggleDnd));
    assert_eq!(audio_mutes(&effects), vec![(id(1), false), (id(2), false)]);
}

#[test]
fn dnd_changed_in_the_settings_mutes_the_views() {
    let (mut core, _) = started(vec![account(1, "slack", "A")]);
    let update = |core: &mut Core, settings: AppSettings| {
        audio_mutes(&core.handle(Input::Ui(UiCommand::UpdateSettings { settings })))
    };
    let dnd = AppSettings {
        dnd: true,
        ..AppSettings::default()
    };
    assert_eq!(update(&mut core, dnd.clone()), vec![(id(1), true)]);
    let unchanged = AppSettings {
        browser: Some("Firefox".into()),
        ..dnd
    };
    assert!(update(&mut core, unchanged).is_empty());
    assert_eq!(
        update(&mut core, AppSettings::default()),
        vec![(id(1), false)]
    );
}

#[test]
fn a_capturing_view_keeps_its_audio_in_dnd() {
    let (mut core, _) = started(vec![account(1, "slack", "A"), account(2, "slack", "B")]);
    set_dnd(&mut core, true);
    let effects = capture(&mut core, 1, true);
    assert_eq!(audio_mutes(&effects), vec![(id(1), false)]);
    assert_eq!(logs(&effects).len(), 1);
    assert!(
        capture(&mut core, 1, true).is_empty(),
        "unchanged -> nothing"
    );
    let effects = set_dnd(&mut core, false);
    assert_eq!(audio_mutes(&effects), vec![(id(2), false)], "1 is unmuted");
    let effects = set_dnd(&mut core, true);
    assert_eq!(audio_mutes(&effects), vec![(id(2), true)]);
    let effects = capture(&mut core, 1, false);
    assert_eq!(audio_mutes(&effects), vec![(id(1), true)], "call over");
}

#[test]
fn capture_without_dnd_mutes_nothing() {
    let (mut core, _) = started(vec![account(1, "slack", "A")]);
    let effects = capture(&mut core, 1, true);
    assert!(audio_mutes(&effects).is_empty());
    let effects = set_dnd(&mut core, true);
    assert!(audio_mutes(&effects).is_empty(), "the call keeps its audio");
    let effects = capture(&mut core, 1, false);
    assert_eq!(audio_mutes(&effects), vec![(id(1), true)]);
}

#[test]
fn the_account_keeps_its_audio_while_its_view_or_a_window_captures() {
    let (mut core, _) = started(vec![account(1, "slack", "A")]);
    set_dnd(&mut core, true);
    let effects = window_capture(&mut core, 1, Some("w1"), true);
    assert_eq!(audio_mutes(&effects), vec![(id(1), false)]);
    assert!(audio_mutes(&capture(&mut core, 1, true)).is_empty());
    assert!(audio_mutes(&window_capture(&mut core, 1, Some("w1"), false)).is_empty());
    assert!(
        window_capture(&mut core, 1, Some("w2"), false).is_empty(),
        "a window that never captured closes"
    );
    let effects = capture(&mut core, 1, false);
    assert_eq!(
        audio_mutes(&effects),
        vec![(id(1), true)],
        "nothing captures"
    );
}

#[test]
fn capture_is_forgotten_with_the_view() {
    let (mut core, _) = started(vec![account(1, "slack", "A"), account(2, "slack", "B")]);
    set_dnd(&mut core, true);
    capture(&mut core, 2, true);
    window_capture(&mut core, 2, Some("w1"), true);
    core.handle(Input::Ui(UiCommand::Hibernate { account: id(2) }));
    let effects = capture(&mut core, 2, true);
    assert!(effects.is_empty(), "no view -> ignored: {effects:?}");
    let effects = core.handle(Input::Ui(UiCommand::Select { account: id(2) }));
    assert_eq!(audio_mutes(&effects), vec![(id(2), true)], "new view muted");
    capture(&mut core, 2, true);
    let effects = update_account(&mut core, 2, |settings| {
        settings.user_agent = Some("chrome".into());
    });
    assert_eq!(destroys(&effects), vec![id(2)]);
    assert_eq!(
        audio_mutes(&effects),
        vec![(id(2), true)],
        "recreated view starts without capture"
    );
}

fn poll(core: &mut Core, n: u128, raw: &str) -> Vec<Effect> {
    core.handle(Input::PollResult {
        account: id(n),
        raw: serde_json::Value::from(raw).to_string(),
    })
}

fn probing(accounts: Vec<Account>) -> (Core, Vec<Effect>) {
    let persisted = Persisted {
        accounts,
        ..Persisted::default()
    };
    let mut core = Core::new(
        Catalog::builtin(),
        persisted,
        Box::new(Uuid::nil),
        UA_PLATFORM.into(),
    );
    core.set_page_capture_detection(true);
    let effects = core.handle(STARTED);
    (core, effects)
}

#[test]
fn without_page_detection_there_is_no_probe_and_the_field_is_ignored() {
    let (mut core, effects) = started(vec![account(1, "slack", "A")]);
    assert!(
        !views(&effects)[0]
            .0
            .init_script
            .contains("__atriumCapturing")
    );
    set_dnd(&mut core, true);
    let effects = poll(&mut core, 1, r#"{"n":[],"u":null,"c":true}"#);
    assert!(audio_mutes(&effects).is_empty());
    assert!(core.audio_muted(id(1)));
}

#[test]
fn page_detection_injects_the_probe_and_follows_the_polled_value() {
    let (mut core, effects) = probing(vec![account(1, "slack", "A")]);
    assert!(
        views(&effects)[0]
            .0
            .init_script
            .contains(crate::CAPTURE_PROBE)
    );
    set_dnd(&mut core, true);
    let effects = poll(&mut core, 1, r#"{"n":[],"u":null,"c":true}"#);
    assert_eq!(audio_mutes(&effects), vec![(id(1), false)]);
    let effects = poll(&mut core, 1, r#"{"n":[],"u":null,"c":true}"#);
    assert!(audio_mutes(&effects).is_empty(), "unchanged -> nothing");
    let effects = poll(&mut core, 1, r#"{"n":[],"u":null,"c":false}"#);
    assert_eq!(audio_mutes(&effects), vec![(id(1), true)]);
}

#[test]
fn a_missing_or_malformed_polled_value_is_not_capturing() {
    let (mut core, _) = probing(vec![account(1, "slack", "A")]);
    set_dnd(&mut core, true);
    poll(&mut core, 1, r#"{"n":[],"u":null,"c":true}"#);
    for raw in [
        r#"{"n":[],"u":null}"#,
        r#"{"c":"yes"}"#,
        r#"{"c":null}"#,
        r#"{"c":1}"#,
    ] {
        let effects = poll(&mut core, 1, raw);
        assert_eq!(audio_mutes(&effects), vec![(id(1), true)], "{raw}");
        poll(&mut core, 1, r#"{"c":true}"#);
    }
}

#[test]
fn a_crashed_view_stops_counting_as_capturing() {
    let (mut core, _) = started(vec![account(1, "slack", "A")]);
    set_dnd(&mut core, true);
    capture(&mut core, 1, true);
    let effects = core.handle(Input::WebProcessTerminated { account: id(1) });
    assert_eq!(audio_mutes(&effects), vec![(id(1), true)]);
}

fn attention(effects: &[Effect]) -> Vec<(bool, bool)> {
    effects_of!(effects, Effect::SetAttention { active, shake } => (*active, *shake))
}

fn playing(core: &mut Core, n: u128, playing: bool) -> Vec<Effect> {
    core.handle(Input::PlayingAudioChanged {
        account: id(n),
        playing,
    })
}

fn ringing_account(n: u128) -> Account {
    let mut account = account(n, "whatsapp", "A");
    account.settings.sound_alert = true;
    account
}

#[test]
fn an_account_rings_while_its_page_plays_sound() {
    let (mut core, _) = started(vec![ringing_account(1)]);
    let effects = playing(&mut core, 1, true);
    assert_eq!(attention(&effects), vec![(true, false)]);
    let account = &last_snapshot(&effects).accounts[0];
    assert!(account.playing_audio && account.ringing);
    assert!(
        attention(&playing(&mut core, 1, true)).is_empty(),
        "unchanged"
    );
    let effects = playing(&mut core, 1, false);
    assert_eq!(attention(&effects), vec![(false, false)]);
    let account = &last_snapshot(&effects).accounts[0];
    assert!(!account.playing_audio && !account.ringing);
}

#[test]
fn without_the_setting_sound_is_shown_but_does_not_ring() {
    let (mut core, _) = started(vec![account(1, "whatsapp", "A")]);
    let effects = playing(&mut core, 1, true);
    assert!(attention(&effects).is_empty());
    let account = &last_snapshot(&effects).accounts[0];
    assert!(account.playing_audio && !account.ringing);
    let effects = update_account(&mut core, 1, |settings| settings.sound_alert = true);
    assert_eq!(attention(&effects), vec![(true, false)]);
}

#[test]
fn a_call_or_dnd_stops_the_ringing() {
    let (mut core, _) = started(vec![ringing_account(1)]);
    playing(&mut core, 1, true);
    assert_eq!(
        attention(&capture(&mut core, 1, true)),
        vec![(false, false)]
    );
    assert_eq!(
        attention(&capture(&mut core, 1, false)),
        vec![(true, false)]
    );
    assert_eq!(attention(&set_dnd(&mut core, true)), vec![(false, false)]);
    assert_eq!(attention(&set_dnd(&mut core, false)), vec![(true, false)]);
}

#[test]
fn shake_follows_the_setting_while_ringing() {
    let (mut core, _) = started(vec![ringing_account(1)]);
    let shake = AppSettings {
        shake_on_alert: true,
        ..AppSettings::default()
    };
    let effects = core.handle(Input::Ui(UiCommand::UpdateSettings { settings: shake }));
    assert!(attention(&effects).is_empty(), "not ringing");
    assert_eq!(attention(&playing(&mut core, 1, true)), vec![(true, true)]);
}

#[test]
fn unloading_the_view_ends_the_sound() {
    let (mut core, _) = started(vec![account(1, "slack", "A"), ringing_account(2)]);
    playing(&mut core, 2, true);
    let effects = core.handle(Input::Ui(UiCommand::Hibernate { account: id(2) }));
    assert_eq!(attention(&effects), vec![(false, false)]);
    assert!(!last_snapshot(&effects).accounts[1].playing_audio);
    assert!(
        playing(&mut core, 2, true).is_empty(),
        "late report ignored"
    );
}

fn tick(core: &mut Core, now_ms: u64) -> Vec<Effect> {
    core.handle(Input::Tick { now_ms })
}

fn ring_titles(effects: &[Effect]) -> Vec<(String, String)> {
    notifies(effects)
        .into_iter()
        .map(|request| (request.title.clone(), request.body.clone()))
        .collect()
}

#[test]
fn a_ring_notifies_once_after_two_seconds() {
    let (mut core, _) = started(vec![ringing_account(1)]);
    tick(&mut core, 1_000);
    assert!(notifies(&playing(&mut core, 1, true)).is_empty());
    assert!(
        notifies(&tick(&mut core, 2_000)).is_empty(),
        "too short yet"
    );
    let effects = tick(&mut core, 3_000);
    assert_eq!(
        ring_titles(&effects),
        vec![("WhatsApp (A)".to_string(), "Ringing".to_string())]
    );
    assert!(notifies(&effects)[0].shim_id.is_none());
    assert!(
        notifies(&tick(&mut core, 4_000)).is_empty(),
        "once per ring"
    );
    playing(&mut core, 1, false);
    tick(&mut core, 5_000);
    playing(&mut core, 1, true);
    tick(&mut core, 6_000);
    assert_eq!(ring_titles(&tick(&mut core, 7_000)).len(), 1, "next ring");
}

#[test]
fn a_short_sound_or_a_muted_account_does_not_notify() {
    let (mut core, _) = started(vec![ringing_account(1)]);
    tick(&mut core, 1_000);
    playing(&mut core, 1, true);
    tick(&mut core, 2_000);
    playing(&mut core, 1, false);
    assert!(notifies(&tick_range(&mut core, 3_000, 30_000)).is_empty());
    update_account(&mut core, 1, |settings| settings.muted = true);
    playing(&mut core, 1, true);
    assert!(notifies(&tick_range(&mut core, 31_000, 60_000)).is_empty());
}
