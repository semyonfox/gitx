mod common;

use std::fs;

use common::git_tool_remote;
use common::registry::Computer;
use common::seed_installed_npm_tool;
use serde_json::json;

fn next(body: &serde_json::Value) -> String {
    body["next"].to_string()
}

#[test]
fn a_first_run_waits_for_a_yes_and_later_runs_need_no_network() {
    let pc = Computer::new();
    pc.registry.publish("holler", "1.0.0", json!({}));

    let (code, plan) = pc.json(&["run", "npm:holler", "--", "hi"]);
    assert_eq!(code, 10);
    assert_eq!(plan["version"], "1.0.0");
    assert!(next(&plan).contains("nodget approve p_"), "{plan}");
    assert!(!plan.to_string().contains("--yes"), "{plan}");
    assert!(!pc.path("home/tools").exists() || pc.find("home/tools", "cli.js").is_empty());

    pc.nodget(&["run", "npm:holler", "--yes", "--", "hi", "two words"])
        .assert()
        .success()
        .stdout("holler 1.0.0 [\"hi\",\"two words\"]\n");

    pc.registry.publish("holler", "2.0.0", json!({}));
    pc.registry.go_down();
    pc.an_hour_passes();
    pc.nodget(&["run", "npm:holler"])
        .assert()
        .success()
        .stdout("holler 1.0.0 []\n");
    pc.nodget(&["run", "npm:holler", "--", "exit", "14"])
        .assert()
        .code(14);
    let report = pc.path("report.json");
    pc.nodget(&["run", "npm:holler", "--report"])
        .arg(&report)
        .args(["--", "exit", "14"])
        .assert()
        .code(14);
    let report: serde_json::Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
    assert_eq!(report["ended_by"], "tool");
}

#[test]
fn a_changed_byte_after_approval_stops_the_run() {
    let pc = Computer::new();
    pc.registry.publish("holler", "1.0.0", json!({}));
    pc.nodget(&["run", "npm:holler", "--yes"])
        .assert()
        .success();

    let entry = pc.find("home/tools", "cli.js").pop().unwrap();
    // same length, so only the contents give it away
    let edited = fs::read_to_string(&entry)
        .unwrap()
        .replace("1.0.0", "6.6.6");
    let mut permissions = fs::metadata(&entry).unwrap().permissions();
    #[cfg(unix)]
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o644);
    #[cfg(windows)]
    permissions.set_readonly(false);
    fs::set_permissions(&entry, permissions).unwrap();
    fs::write(&entry, edited).unwrap();
    let (code, error) = pc.json(&["run", "npm:holler"]);
    assert_eq!(code, 14);
    assert!(next(&error).contains("nodget repair"), "{error}");

    pc.nodget(&["repair", "npm:holler"]).assert().success();
    pc.nodget(&["run", "npm:holler"])
        .assert()
        .success()
        .stdout("holler 1.0.0 []\n");
}

#[test]
fn a_file_swapped_by_the_registry_never_runs() {
    let pc = Computer::new();
    pc.registry.publish("holler", "1.0.0", json!({}));
    pc.registry.swap("holler", "1.0.0");
    let (code, _) = pc.json(&["run", "npm:holler", "--yes"]);
    assert_eq!(code, 16);
    assert!(pc.find("home/tools", "cli.js").is_empty());
}

#[test]
fn a_cached_file_edited_after_the_plan_is_fetched_again_or_refused() {
    let pc = Computer::new();
    pc.registry.publish("holler", "1.0.0", json!({}));
    let (_, plan) = pc.json(&["plan", "run", "npm:holler"]);
    let id = plan["plan"].as_str().unwrap().to_string();
    let cached: Vec<_> = walkdir(&pc.path("cache/npm/tarballs"));
    assert_eq!(cached.len(), 1);
    fs::write(&cached[0], b"not the approved file").unwrap();
    fs::write(pc.path("rules.toml"), "default = \"allow\"\n").unwrap();
    pc.registry.go_down();
    let (code, _) = pc.json(&["apply", &id]);
    assert!([15, 16].contains(&code), "{code}");
    assert!(pc.find("home/tools", "cli.js").is_empty());
}

fn walkdir(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect()
}

#[test]
fn an_agent_cannot_approve_its_own_plan() {
    let pc = Computer::new();
    pc.registry.publish("holler", "1.0.0", json!({}));
    let (_, plan) = pc.json(&["plan", "run", "npm:holler"]);
    let id = plan["plan"].as_str().unwrap();
    assert_eq!(pc.json(&["approve", id]).0, 10);
    assert_eq!(pc.json(&["apply", id]).0, 10);
    fs::remove_file(pc.path("rules.toml")).unwrap();
    assert_eq!(pc.json(&["run", "npm:holler", "--yes"]).0, 10);
    let mut version = json!(null);
    pc.registry
        .edit("holler", |list| version = list["versions"]["1.0.0"].clone());
    pc.registry.serve("/holler/1.0.0", &version);
    assert_eq!(pc.json(&["exec", "holler@1.0.0", "--yes"]).0, 10);
    // an older install agreed to other bytes under the same name and version
    seed_installed_npm_tool(&pc.path("home"), "old", "npm:holler", "npm:holler@1.0.0");
    assert_eq!(pc.json(&["exec", "holler@1.0.0", "--yes"]).0, 10);
    // adding to the project is its own business, running new code is not
    fs::write(pc.path("work/package.json"), "{}").unwrap();
    let (_, add) = pc.json(&["add", "npm:howler", "--preview"]);
    assert!(add.to_string().contains("--ignore-scripts"), "{add}");
    assert_eq!(pc.json(&["rules", "set", "yes-flag", "on"]).0, 10);
    assert_eq!(pc.json(&["rules", "allow", "npm:holler"]).0, 10);
    assert_eq!(pc.json(&["rules", "refuse", "npm:holler"]).0, 0);
    assert_eq!(pc.json(&["rules", "forget", "npm:holler"]).0, 10);
    pc.nodget(&["rules", "set", "default", "refuse"])
        .assert()
        .success();
    assert_eq!(pc.json(&["rules", "set", "default", "ask"]).0, 10);
    assert_eq!(pc.json(&["rules", "ask", "npm:other"]).0, 10);
    // the older command hands over to npm, and has to ask the same rules
    assert_eq!(pc.json(&["exec", "holler", "--yes"]).0, 11);
}

#[test]
fn install_update_and_undo_keep_a_working_command() {
    let pc = Computer::new();
    pc.registry.publish("holler", "1.0.0", json!({}));
    pc.nodget(&["install", "npm:holler", "--yes"])
        .assert()
        .success();
    assert_eq!(
        pc.installed("holler", &["a b"]),
        (0, "holler 1.0.0 [\"a b\"]".into())
    );
    assert_eq!(pc.installed("holler", &["exit", "42"]).0, 42);

    pc.registry.publish("holler", "1.1.0", json!({}));
    pc.an_hour_passes();
    let (code, check) = pc.json(&["update", "--all", "--check"]);
    assert_eq!((code, &check["tools"][0]["to"]), (0, &json!("1.1.0")));
    assert_eq!(pc.installed("holler", &[]).1, "holler 1.0.0 []");
    // the same author and nothing risky, so the yes given before covers it
    pc.nodget(&["update", "holler"]).assert().success();
    assert_eq!(pc.installed("holler", &[]).1, "holler 1.1.0 []");

    // naming another version replaces it, and undo knows the one before
    pc.nodget(&["install", "npm:holler@1.0.0", "--yes"])
        .assert()
        .success();
    assert_eq!(pc.installed("holler", &[]).1, "holler 1.0.0 []");
    pc.nodget(&["undo", "holler"]).assert().success();

    pc.registry
        .publish_as("holler", "1.2.0", json!({}), "mallory", 400);
    pc.an_hour_passes();
    let (code, stop) = pc.json(&["update", "holler"]);
    assert_eq!(code, 10);
    assert!(stop.to_string().contains("mallory"), "{stop}");
    assert_eq!(pc.installed("holler", &[]).1, "holler 1.1.0 []");

    pc.registry.go_down();
    pc.nodget(&["undo", "holler"]).assert().success();
    assert_eq!(pc.installed("holler", &[]).1, "holler 1.0.0 []");
    pc.nodget(&["cache", "prune"]).assert().success();
    pc.nodget(&["undo", "holler"]).assert().success();
    assert_eq!(pc.installed("holler", &[]).1, "holler 1.1.0 []");

    pc.nodget(&["remove", "holler"]).assert().success();
    assert!(!pc.command("holler").exists());
}

#[test]
fn a_yes_reaches_no_further_than_what_was_asked() {
    let pc = Computer::new();
    pc.registry.publish("holler", "1.0.0", json!({}));
    pc.registry.publish("holler", "1.1.0", json!({}));
    pc.nodget(&["install", "npm:holler@1.1.0", "--yes"])
        .assert()
        .success();
    // routine updates go forward, or a hole that was closed could come back
    assert_eq!(pc.json(&["run", "npm:holler@1.0.0"]).0, 10);
    // `git` already means something to whoever types it
    let (code, plan) = pc.json(&["plan", "install", "npm:holler@1.1.0", "--as", "git"]);
    assert_eq!((code, &plan["installed_as"]), (10, &json!("git")), "{plan}");
    assert!(plan["hides"].is_string(), "{plan}");
    // switching a source off also stops what came from it before
    pc.nodget(&["rules", "set", "off", "npm"])
        .assert()
        .success();
    assert_eq!(pc.installed("holler", &[]).0, 11);
}

#[test]
fn malware_found_after_a_yes_stops_the_tool() {
    let pc = Computer::new();
    pc.registry.publish("holler", "1.0.0", json!({}));
    let osv = |args: &[&str]| {
        let mut command = pc.nodget(args);
        command.env("NODGET_OSV_URL", &pc.registry.url);
        command.output().unwrap()
    };
    let (_, plan) = pc.json(&["run", "npm:holler"]);
    let id = plan["tool_id"].as_str().unwrap_or_else(|| panic!("{plan}"));
    assert!(osv(&["run", "npm:holler", "--yes"]).status.success());
    let found = json!({"results": [{"vulns": [{"id": "MAL-2026-1"}]}]});
    pc.registry.serve("/v1/querybatch", &found);
    // only the person can switch the check off, never the project
    let project = pc.path("work/.nodget");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("rules.toml"), "off = [\"osv\"]\n").unwrap();
    // what a run starts by itself once a day
    assert!(osv(&["refresh-recall", id]).status.success());
    for tool in ["npm:holler", "npm:holler@latest"] {
        let run = osv(&["run", tool]);
        assert_eq!(run.status.code(), Some(11));
        assert!(String::from_utf8_lossy(&run.stderr).contains("MAL-2026-1"));
    }
}

#[test]
fn install_scripts_are_refused_until_they_are_part_of_the_plan() {
    let pc = Computer::new();
    let marker = pc.path("script-ran");
    let shown = marker.display().to_string().replace('\\', "/");
    let script = json!({"scripts": {
        "postinstall": format!("node -e \"require('fs').writeFileSync('{shown}','')\"")
    }});
    pc.registry.publish("setup", "1.0.0", script);
    // the registry can leave the script out, only the file cannot
    pc.registry.edit("setup", |package| {
        let version = &mut package["versions"]["1.0.0"];
        version["hasInstallScript"] = json!(false);
        version["scripts"] = json!({});
    });
    let (code, _) = pc.json(&["run", "npm:setup", "--yes"]);
    assert_eq!(code, 11);
    assert!(!marker.exists());
    pc.nodget(&["run", "npm:setup", "--allow-scripts", "--yes"])
        .assert()
        .success();
    assert!(marker.exists());
}

#[test]
fn a_release_from_this_morning_is_skipped_with_a_reason() {
    let pc = Computer::new();
    pc.registry.publish("holler", "1.0.0", json!({}));
    pc.registry
        .publish_as("holler", "1.1.0", json!({}), "ada", 3);
    let (_, plan) = pc.json(&["plan", "run", "npm:holler"]);
    assert_eq!(plan["version"], "1.0.0");
    assert!(plan.to_string().contains("1.1.0"), "{plan}");
}

#[test]
fn a_private_name_is_never_looked_up_in_public() {
    let pc = Computer::new();
    let private = common::registry::Registry::start();
    private.publish("@acme/holler", "1.0.0", json!({}));
    pc.registry.publish("@acme/holler", "9.0.0", json!({}));
    let rules = format!(
        "default = \"allow\"\n[sources.team]\nkind = \"npm\"\nurl = \"{}\"\n[bind]\n\"npm:@acme/*\" = \"team\"\n",
        private.url
    );
    fs::write(pc.path("rules.toml"), rules).unwrap();
    pc.nodget(&["run", "npm:@acme/holler"])
        .assert()
        .success()
        .stdout("holler 1.0.0 []\n");
    private.go_down();
    pc.an_hour_passes();
    let (code, _) = pc.json(&["run", "npm:@acme/other"]);
    assert_eq!(code, 15);
    assert_eq!(pc.registry.asked(), Vec::<String>::new());
}

#[test]
fn a_project_can_tighten_your_rules_but_not_loosen_them() {
    let pc = Computer::new();
    pc.registry.publish("holler", "1.0.0", json!({}));
    let project = pc.path("work/.nodget");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("rules.toml"), "default = \"allow\"\n").unwrap();
    assert_eq!(pc.json(&["run", "npm:holler"]).0, 10);
    fs::write(pc.path("rules.toml"), "default = \"allow\"\n").unwrap();
    fs::write(
        project.join("rules.toml"),
        "[[rule]]\ntools = [\"npm:holler\"]\nanswer = \"deny\"\n",
    )
    .unwrap();
    assert_eq!(pc.json(&["run", "npm:holler"]).0, 11);
    fs::write(pc.path("rules.toml"), "default = \"alow\"\n").unwrap();
    assert_eq!(pc.json(&["run", "npm:holler"]).0, 11);
}

#[test]
fn an_unclear_or_missing_name_gets_choices_not_a_guess() {
    let pc = Computer::new();
    let (code, error) = pc.json(&["run", "holler"]);
    assert_eq!(code, 12);
    assert!(next(&error).contains("npm:holler"), "{error}");
    assert_eq!(pc.json(&["run", "npm:shuot"]).0, 12);
    assert_eq!(pc.json(&["install", "npm:x", "--as", "../x"]).0, 12);
}

#[test]
fn install_never_hides_or_replaces_a_command_it_did_not_make() {
    let pc = Computer::new();
    pc.registry.publish("git", "1.0.0", json!({}));
    assert_eq!(pc.json(&["install", "npm:git", "--yes"]).0, 11);
    pc.nodget(&["install", "npm:git", "--as", "other-git", "--yes"])
        .assert()
        .success();
    let shim = pc.command("other-git");
    fs::write(&shim, "echo mine\n").unwrap();
    assert_eq!(pc.json(&["remove", "other-git"]).0, 11);
    assert_eq!(fs::read_to_string(&shim).unwrap(), "echo mine\n");
}

#[cfg(unix)]
#[test]
fn a_tool_from_an_older_nodget_is_listed_and_moved_over_by_update() {
    let pc = Computer::new();
    pc.registry.publish("demo", "1.0.0", json!({}));
    seed_installed_npm_tool(&pc.path("home"), "demo", "npm:demo", "npm:demo@1.0.0");
    fs::write(pc.path("home/installed/broken.json"), "{ not json").unwrap();
    pc.nodget(&["list"])
        .assert()
        .success()
        .stdout(predicates::str::contains("demo"))
        .stderr(predicates::str::contains("skipping damaged install record"));
    pc.nodget(&["update", "demo", "--yes"]).assert().success();
    assert_eq!(pc.installed("demo", &["x"]).1, "demo 1.0.0 [\"x\"]");
}

#[test]
fn a_git_tool_goes_through_the_same_steps() {
    let pc = Computer::new();
    let repo = tempfile::tempdir().unwrap();
    let manifest = "schema = 1\nname = \"text-tool\"\nruntime = \"node\"\nentry = \"run.js\"\n";
    let body = "console.log(`ran ${process.argv[2]}`)\n";
    let remote = git_tool_remote(repo.path(), manifest, "run.js", body);
    let tool = format!("{remote}@main");
    assert_eq!(pc.json(&["install", &tool]).0, 10);
    pc.nodget(&["install", &tool, "--yes"]).assert().success();
    fs::remove_dir_all(repo.path().join("remote.git")).unwrap();
    assert_eq!(pc.installed("text-tool", &["ok"]).1, "ran ok");
}

#[test]
fn every_command_answers_a_program_in_json() {
    let pc = Computer::new();
    pc.registry.publish("holler", "1.0.0", json!({}));
    pc.nodget(&["install", "npm:holler", "--yes"])
        .assert()
        .success();
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/minimal-tool");
    for args in [
        &["list"][..],
        &["doctor"],
        &["capabilities"],
        &["rules"],
        &["rules", "set", "wait-hours", "72"],
        &["approvals"],
        &["source", "add", "team", "https://npm.example.test"],
        &["cache", "list"],
        &["cache", "prune", "--dry-run"],
        &["search", "holler", "--offline"],
        &["inspect", folder],
        &["plan", "run", "npm:holler"],
        &["repair", "holler"],
        &["update", "--all"],
        &["undo", "holler"],
        &["start", "nothing"],
        &["run", "npm:holler", "--no-such-option"],
        &["remove", "holler"],
        &["remove", "holler"],
        &["cache", "clear"],
    ] {
        // panics on anything else
        pc.json(args);
    }
}

#[test]
fn a_list_of_new_tools_waits_for_one_yes_command() {
    let pc = Computer::new();
    pc.registry.publish("holler", "1.0.0", json!({}));
    pc.registry.publish("whisper", "1.0.0", json!({}));
    let add = ["--add", "npm:holler", "--add", "npm:whisper", "--yes"];
    pc.nodget(&["prepare", "."]).args(add).assert().success();
    // another computer, which has the list and nothing else
    let output = pc
        .nodget(&["prepare", ".", "--json"])
        .env("NODGET_HOME", pc.path("second"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(10));
    let stop: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(stop["plans"].as_array().unwrap().len(), 2, "{stop}");
    for plan in stop["plans"].as_array().unwrap() {
        assert!(next(&stop).contains(plan["plan"].as_str().unwrap()));
    }
}
