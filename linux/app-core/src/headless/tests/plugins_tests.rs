use super::*;
use guesthouse_plugins_core::{MachinePlugins, SettingValue};

const WATCHER: &str = "api = 1\nid = \"watcher\"\nname = \"Watcher\"\nversion = \"1.0.0\"\nrun = \"external\"\n\
                       capabilities = [\"events\"]\n";

/// The SHA-256 a refused `plugins enable` names, for its `--yes`.
fn named_sha256(failure: &str) -> &str {
    let after = failure.rsplit_once("--sha256 ").expect("a SHA-256").1;
    after.split_once(' ').expect("the end of the sentence").0
}

fn with_plugin(scratch: &Scratch) -> (Context, Machine) {
    let context = scratch_context(scratch);
    scratch.write("download/watcher/plugin.toml", WATCHER);
    let machine = make(&context, "win", "Win 11", Kind::Windows);
    (context, machine)
}

#[test]
fn a_plugin_is_added_listed_and_turned_on_only_once_the_user_says_yes() {
    let scratch = Scratch::new();
    let (context, machine) = with_plugin(&scratch);
    let (text, result) = said(&context, "plugins list");
    result.unwrap();
    assert!(text.starts_with("There are no plugins yet."), "{text}");
    let folder = scratch.path("download/watcher");
    let (text, result) = said(&context, &format!("plugins install {}", folder.display()));
    result.unwrap();
    assert_eq!(
        text,
        "Added Watcher 1.0.0 as watcher.\nIt asks for events.\nplugins enable MACHINE watcher turns it on for a machine.\n"
    );
    let (text, _) = said(&context, "plugins list win");
    assert_eq!(text, "watcher  1.0.0  yours  Off for this machine.\n");

    let (_, result) = said(&context, "plugins enable win watcher");
    let Err(Problem::Failed(failure)) = result else { panic!("it went ahead without a yes") };
    assert!(
        failure.0.starts_with("Watcher hasn't been added to this machine.\n")
            && failure.0.contains("runs as you"),
        "{failure}"
    );
    assert!(failure.0.ends_with(" to turn it on."), "{failure}");
    assert!(MachinePlugins::read(&machine.folder(&context)).plugins.is_empty(), "nothing changed");
    let sha256 = named_sha256(&failure.0).to_owned();
    assert_eq!(sha256.len(), 64, "{failure}");
    let (_, result) = said(&context, "plugins enable win watcher --yes");
    assert!(result.is_err(), "a yes goes with the SHA-256 it is for");

    let (text, result) = said(&context, &format!("plugins enable win watcher --yes --sha256 {sha256}"));
    result.unwrap();
    assert_eq!(text, "watcher is on for Win 11.\n");
    let (text, _) = said(&context, "plugins list win");
    assert_eq!(text, "watcher  1.0.0  yours  On. It runs while the machine does.\n");
    let (text, _) = said(&context, "plugins list win --json");
    let listed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(listed["plugins"][0]["run"], "external");
    assert_eq!(listed["plugins"][0]["machine"]["enabled"], true);

    let (text, result) = said(&context, "plugins disable win watcher");
    result.unwrap();
    assert_eq!(text, "watcher is off for Win 11.\n");
    let (text, result) = said(&context, "plugins enable win watcher");
    result.unwrap();
    assert_eq!(text, "watcher is on for Win 11.\n", "what was agreed to is kept");
}

#[test]
fn a_changed_plugin_asks_again_and_removing_takes_it_off() {
    let scratch = Scratch::new();
    let (context, machine) = with_plugin(&scratch);
    let folder = scratch.path("download/watcher");
    said(&context, &format!("plugins install {}", folder.display())).1.unwrap();
    let Err(Problem::Failed(asked)) = said(&context, "plugins enable win watcher").1 else { panic!() };
    said(&context, &format!("plugins enable win watcher --yes --sha256 {}", named_sha256(&asked.0)))
        .1
        .unwrap();
    scratch.write("download/watcher/notes.txt", "new");
    let (text, _) = said(&context, &format!("plugins install {}", folder.display()));
    assert!(text.contains("takes the place of the copy before"), "{text}");
    let (text, _) = said(&context, "plugins list win");
    assert!(text.contains("Watcher has changed since you said yes to it"), "{text}");
    let (_, result) = said(&context, "plugins remove watcher");
    assert!(result.is_err(), "it asks first");
    let (text, result) = said(&context, "plugins remove watcher --yes");
    result.unwrap();
    assert_eq!(text, "Removed Watcher.\n");
    assert!(MachinePlugins::read(&machine.folder(&context)).plugins.is_empty());
}

#[test]
fn a_yes_is_only_for_the_folder_whose_sentences_were_read() {
    let scratch = Scratch::new();
    let (context, machine) = with_plugin(&scratch);
    let folder = scratch.path("download/watcher");
    said(&context, &format!("plugins install {}", folder.display())).1.unwrap();
    let Err(Problem::Failed(asked)) = said(&context, "plugins enable win watcher").1 else { panic!() };
    let seen = named_sha256(&asked.0).to_owned();
    let copy = context.paths.your_plugins().join("watcher/plugin.toml");
    let more = WATCHER.replace("[\"events\"]", "[\"events\", \"watch-screen\"]");
    std::fs::write(&copy, more).unwrap();
    let (_, result) = said(&context, &format!("plugins enable win watcher --yes --sha256 {seen}"));
    let Err(Problem::Failed(again)) = result else { panic!("it took a yes to what it was before") };
    assert!(again.0.starts_with("Its folder isn't the one --sha256 names any more"), "{again}");
    assert!(again.0.contains("screen"), "it says what it asks for now: {again}");
    assert!(MachinePlugins::read(&machine.folder(&context)).plugins.is_empty(), "nothing changed");
    let now = named_sha256(&again.0);
    assert_ne!(now, seen);
    said(&context, &format!("plugins enable win watcher --yes --sha256 {now}")).1.unwrap();
    let record = MachinePlugins::read(&machine.folder(&context));
    assert_eq!(record.plugins["watcher"].granted, ["events", "watch-screen"]);
}

#[test]
fn a_setting_is_set_for_the_machine_or_for_every_machine_as_its_row_says() {
    let scratch = Scratch::new();
    let (context, machine) = with_plugin(&scratch);
    let rows = "[[setting]]\nkey = \"level\"\nlabel = \"Level\"\nkind = \"number\"\nmin = 1\nmax = 9\ndefault = 3\n\
                [[setting]]\nkey = \"look\"\nlabel = \"Look\"\nkind = \"choice\"\nchoices = [\"plain\", \"bold\"]\n\
                default = \"plain\"\nscope = \"app\"\n";
    scratch.write("download/watcher/plugin.toml", format!("{WATCHER}{rows}"));
    said(&context, &format!("plugins install {}", scratch.path("download/watcher").display())).1.unwrap();
    let (_, result) = said(&context, "plugins set win watcher level 5");
    let Err(Problem::Failed(failure)) = result else { panic!("a machine's value went nowhere") };
    assert_eq!(failure.0, "Watcher hasn't been added to Win 11, so it keeps nothing for it yet.");
    let Err(Problem::Failed(asked)) = said(&context, "plugins enable win watcher").1 else { panic!() };
    said(&context, &format!("plugins enable win watcher --yes --sha256 {}", named_sha256(&asked.0)))
        .1
        .unwrap();

    let (text, result) = said(&context, "plugins set win watcher level 5");
    result.unwrap();
    assert_eq!(text, "watcher's level is 5 on Win 11.\n");
    let record = MachinePlugins::read(&machine.folder(&context));
    assert_eq!(record.plugins["watcher"].settings["level"], SettingValue::Number(5));
    let (text, result) = said(&context, "plugins set win watcher look bold");
    result.unwrap();
    assert_eq!(text, "watcher's look is \"bold\" on every machine.\n");
    let app = guesthouse_plugins_core::AppPlugins::read(&context.paths.plugin_settings());
    assert_eq!(app.settings["watcher"]["look"], SettingValue::Text("bold".into()));
    for (asked, refused) in [
        ("level 12", "level is from 1 to 9."),
        ("level many", "level is a whole number."),
        ("look loud", "look is one of plain, bold."),
        ("colour red", "Watcher has no setting called colour."),
    ] {
        let (_, result) = said(&context, &format!("plugins set win watcher {asked}"));
        let Err(Problem::Failed(failure)) = result else { panic!("{asked} was taken") };
        assert_eq!(failure.0, refused);
    }

    let (text, _) = said(&context, "plugins list win --json");
    let listed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(listed["plugins"][0]["settings"][0]["key"], "level");
    assert_eq!(listed["plugins"][0]["settings"][1]["scope"], "app");
    assert_eq!(listed["plugins"][0]["machine"]["settings"], serde_json::json!({"level": 5, "look": "bold"}));
}

#[test]
fn a_plugins_log_is_where_its_program_writes() {
    let scratch = Scratch::new();
    let (context, _) = with_plugin(&scratch);
    let (text, result) = said(&context, "plugins logs win watcher");
    result.unwrap();
    assert!(text.ends_with("Its program has written nothing on Win 11 yet.\n"), "{text}");
    let log = crate::plugins::log_file(&context, "win", "watcher");
    scratch.write(log.strip_prefix(scratch.root()).unwrap().to_str().unwrap(), "hello\n\u{1b}[2J\n");
    let (text, _) = said(&context, "plugins logs win watcher");
    assert!(text.ends_with("hello\n<1b>[2J\n"), "{text}");
}

#[test]
fn a_folder_that_is_not_a_plugin_is_listed_in_plain_text() {
    let scratch = Scratch::new();
    let (context, _) = with_plugin(&scratch);
    let manifest = context.paths.your_plugins().join("odd/plugin.toml");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    std::fs::write(&manifest, format!("{WATCHER}\"\\u001b]0;x\\u0007\" = 1\n")).unwrap();
    let (text, result) = said(&context, "plugins list");
    result.unwrap();
    assert!(text.contains("it has <1b>]0;x<07>, which is not a key"), "{text:?}");
    assert!(!text.contains('\u{1b}'), "{text:?}");
}

#[test]
fn the_plugins_words_are_checked() {
    assert!(usage_of("plugins").contains("plugins needs list"));
    assert!(usage_of("plugins enable win").contains("plugins needs list"));
    assert!(usage_of("plugins install a --yes").contains("plugins needs list"));
    assert!(usage_of("plugins enable win a --sha256 0").contains("--yes with --sha256"));
    assert!(usage_of("plugins list --sha256 0").contains("only for enable"));
    assert!(usage_of("plugins set win a key").contains("plugins needs list"));
}

#[test]
fn guest_targets_apply_to_consent_settings_and_startup() {
    use crate::plugins;
    let scratch = Scratch::new();
    let (context, mut machine) = with_plugin(&scratch);
    let other = make(&context, "other", "Ubuntu", Kind::Linux);
    scratch.write("download/watcher/plugin.toml", format!("{WATCHER}targets=['windows']\n"));
    let entry = plugins::install(&context, &scratch.path("download/watcher")).unwrap();
    let digest = guesthouse_plugins_core::folder_sha256(&entry.folder).unwrap();
    let (text, result) = said(&context, "plugins list other --json");
    result.unwrap();
    let listed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(listed["plugins"][0]["machine"]["unfit"], "Requires Windows.");
    for command in [
        "plugins enable other watcher".to_owned(),
        format!("plugins enable other watcher --yes --sha256 {digest}"),
    ] {
        let (_, Err(Problem::Failed(reason))) = said(&context, &command) else { panic!("expected refusal") };
        assert_eq!(reason.0, "Requires Windows.");
    }
    assert!(MachinePlugins::read(&other.folder(&context)).plugins.is_empty());
    assert_eq!(
        plugins::set_setting(&context, &other, "watcher", "key", "x").unwrap_err().0,
        "Requires Windows."
    );
    plugins::enable(&context, &machine, "watcher", Some(&digest)).unwrap();
    assert_eq!(plugins::runnable(&context, &machine).len(), 1);
    machine.kind = Kind::Linux;
    assert!(plugins::runnable(&context, &machine).is_empty());
    plugins::disable(&context, &machine, "watcher").unwrap();
}
