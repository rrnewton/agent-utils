//! `#3136 chat-skill-link-check`: doctor names a bridged team whose
//! agents can't load the chat skill, and leaves every other team
//! alone.

use super::*;

/// A team root with a registry named as setup names one. No record
/// stands in it, so doctor needs no Herdr census and the registry
/// findings are the whole report.
fn team() -> Fixture {
    let fixture = Fixture::new().with_registry_name(".agentctl");
    fs::create_dir_all(fixture.root.join(".agentctl")).unwrap();
    fixture
}

/// One proved bridge serving the fixture's registry, under its
/// `bridges/` where discovery finds it without the per-user index.
fn bridge(fixture: &Fixture) {
    let state = fixture
        .root
        .join(fixture.registry_name)
        .join("bridges/bridge-a");
    fs::create_dir_all(state.parent().unwrap()).unwrap();
    crate::chat_runtime::BridgeState::initialize(&state, crate::chat_runtime::tests::config())
        .unwrap();
}

/// A skill directory outside the team root, as the suite checkout
/// holds one, naming `name` in its frontmatter.
fn skill(fixture: &Fixture, directory: &str, name: &str) -> PathBuf {
    let path = fixture.root.join(directory);
    fs::create_dir_all(&path).unwrap();
    fs::write(
        path.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: a fixture skill\n---\n\nBody.\n"),
    )
    .unwrap();
    path
}

fn link(target: &Path, path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, path).unwrap();
}

/// The shape setup writes: the chat skill linked once under
/// `.agents/skills`, with `.claude/skills` pointing at that directory.
fn link_as_setup_does(fixture: &Fixture) {
    let target = skill(fixture, "suite/skills/agentctl-chat", "agentctl-chat");
    link(&target, &fixture.root.join(".agents/skills/agentctl-chat"));
    link(
        Path::new("../.agents/skills"),
        &fixture.root.join(".claude/skills"),
    );
}

fn registry_findings(fixture: &Fixture) -> Vec<Value> {
    fixture.manager().doctor(false).unwrap()["registry"]
        .as_array()
        .unwrap()
        .clone()
}

/// The findings as `(path, problem)` pairs, so a test names the
/// whole verdict rather than one row of it.
fn problems(fixture: &Fixture) -> Vec<(String, String)> {
    registry_findings(fixture)
        .iter()
        .map(|row| {
            assert_eq!(row["finding"], "chat-skill-link", "{row}");
            (
                row["path"].as_str().unwrap().to_owned(),
                row["problem"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[test]
fn an_unbridged_team_owes_no_chat_skill() {
    let fixture = team();
    let report = fixture.manager().doctor(false).unwrap();
    assert_eq!(report["registry"], json!([]), "{report}");
    assert_eq!(report["clean"], true, "{report}");
}

#[test]
fn a_bridged_team_without_the_skill_gets_one_finding_per_path() {
    let fixture = team();
    bridge(&fixture);
    let report = fixture.manager().doctor(false).unwrap();
    assert_eq!(report["clean"], false, "{report}");
    assert_eq!(
        problems(&fixture),
        [
            (
                ".agents/skills/agentctl-chat".to_owned(),
                "missing".to_owned()
            ),
            (
                ".claude/skills/agentctl-chat".to_owned(),
                "missing".to_owned()
            ),
        ]
    );
    let row = &registry_findings(&fixture)[0];
    assert!(
        row["detail"]
            .as_str()
            .unwrap()
            .starts_with("a chat bridge serves this registry, but .agents/skills/agentctl-chat"),
        "{row}"
    );
    assert!(row["remedy"].as_str().unwrap().contains("rerun"), "{row}");
}

#[test]
fn both_correct_shapes_are_clean() {
    // Setup's shape, where one link serves both paths.
    let fixture = team();
    bridge(&fixture);
    link_as_setup_does(&fixture);
    let report = fixture.manager().doctor(false).unwrap();
    assert_eq!(report["registry"], json!([]), "{report}");
    assert_eq!(report["clean"], true, "{report}");

    // Two real directories, each holding its own link.
    let fixture = team();
    bridge(&fixture);
    let target = skill(&fixture, "suite/skills/agentctl-chat", "agentctl-chat");
    link(&target, &fixture.root.join(".agents/skills/agentctl-chat"));
    link(&target, &fixture.root.join(".claude/skills/agentctl-chat"));
    assert_eq!(problems(&fixture), [], "two real directories");
}

#[test]
fn one_path_alone_does_not_pass() {
    let fixture = team();
    bridge(&fixture);
    let target = skill(&fixture, "suite/skills/agentctl-chat", "agentctl-chat");
    link(&target, &fixture.root.join(".agents/skills/agentctl-chat"));
    assert_eq!(
        problems(&fixture),
        [(
            ".claude/skills/agentctl-chat".to_owned(),
            "missing".to_owned()
        )]
    );
}

#[test]
fn a_copy_a_broken_link_and_the_wrong_skill_are_each_named() {
    for (case, expected) in [
        ("copy", "not-a-link"),
        ("broken", "broken-link"),
        ("loop", "broken-link"),
        ("wrong", "not-the-chat-skill"),
        ("file", "not-the-chat-skill"),
        ("unreadable", "unreadable"),
    ] {
        let fixture = team();
        bridge(&fixture);
        let agents = fixture.root.join(".agents/skills/agentctl-chat");
        match case {
            "copy" => {
                let source = skill(&fixture, "suite/skills/agentctl-chat", "agentctl-chat");
                fs::create_dir_all(&agents).unwrap();
                fs::copy(source.join("SKILL.md"), agents.join("SKILL.md")).unwrap();
            }
            "broken" => link(&fixture.root.join("gone"), &agents),
            "loop" => link(&agents, &agents),
            "wrong" => {
                let target = skill(&fixture, "suite/skills/other", "agentctl");
                link(&target, &agents);
            }
            "file" => {
                let target = fixture.root.join("suite/notes.md");
                fs::create_dir_all(target.parent().unwrap()).unwrap();
                fs::write(&target, "not a skill\n").unwrap();
                link(&target, &agents);
            }
            _ => {
                let target = skill(&fixture, "suite/skills/agentctl-chat", "agentctl-chat");
                fs::set_permissions(target.join("SKILL.md"), fs::Permissions::from_mode(0o000))
                    .unwrap();
                link(&target, &agents);
            }
        }
        // The second path links through the first directory, so it
        // earns the same verdict rather than hiding behind it.
        link(
            Path::new("../.agents/skills"),
            &fixture.root.join(".claude/skills"),
        );
        assert_eq!(
            problems(&fixture),
            [
                (
                    ".agents/skills/agentctl-chat".to_owned(),
                    expected.to_owned()
                ),
                (
                    ".claude/skills/agentctl-chat".to_owned(),
                    expected.to_owned()
                ),
            ],
            "{case}"
        );
        // Leave the fixture removable.
        let sealed = fixture.root.join("suite/skills/agentctl-chat/SKILL.md");
        if sealed.exists() {
            let _ = fs::set_permissions(&sealed, fs::Permissions::from_mode(0o600));
        }
    }
}

#[test]
fn a_registry_that_is_not_a_teams_owes_nothing() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.root.join("registry")).unwrap();
    bridge(&fixture);
    assert_eq!(problems(&fixture), []);
}

/// The fixture's manager with user-level skill directories under its
/// root, one per harness, so no test reads the real account.
fn user_manager(fixture: &Fixture) -> ManagedAgents<'_, Fake> {
    fixture.manager().with_chat_skill_user_directories(vec![
        ("agents", fixture.root.join("user/agents")),
        ("codex", fixture.root.join("user/codex")),
        ("claude", fixture.root.join("user/claude")),
        ("muse", fixture.root.join("user/muse")),
    ])
}

fn user_problems(fixture: &Fixture) -> Vec<(String, String)> {
    user_manager(fixture).doctor(false).unwrap()["registry"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["path"].as_str().unwrap().to_owned(),
                row["problem"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[test]
fn user_level_links_cover_a_team_that_has_none() {
    // One link per harness for the account, nothing in the harness.
    let fixture = team();
    bridge(&fixture);
    let target = skill(&fixture, "suite/skills/agentctl-chat", "agentctl-chat");
    link(&target, &fixture.root.join("user/codex/agentctl-chat"));
    assert_eq!(
        user_problems(&fixture),
        [(
            ".claude/skills/agentctl-chat".to_owned(),
            "missing".to_owned()
        )],
        "one harness alone doesn't cover the other path"
    );
    link(&target, &fixture.root.join("user/claude/agentctl-chat"));
    let report = user_manager(&fixture).doctor(false).unwrap();
    assert_eq!(report["registry"], json!([]), "{report}");
    assert_eq!(report["clean"], true, "{report}");

    // Muse's user link covers the shared agents path just as well,
    // so a team that runs no Codex owes no Codex link.
    let fixture = team();
    bridge(&fixture);
    let target = skill(&fixture, "suite/skills/agentctl-chat", "agentctl-chat");
    link(&target, &fixture.root.join("user/muse/agentctl-chat"));
    link(&target, &fixture.root.join("user/claude/agentctl-chat"));
    assert_eq!(user_problems(&fixture), []);

    // The shared user directory counts on its own, since harnesses
    // read it at user level too.
    let fixture = team();
    bridge(&fixture);
    let target = skill(&fixture, "suite/skills/agentctl-chat", "agentctl-chat");
    link(&target, &fixture.root.join("user/agents/agentctl-chat"));
    link(&target, &fixture.root.join("user/claude/agentctl-chat"));
    assert_eq!(user_problems(&fixture), []);
}

#[test]
fn a_bad_user_link_is_named_rather_than_called_missing() {
    let fixture = team();
    bridge(&fixture);
    let target = skill(&fixture, "suite/skills/agentctl-chat", "agentctl-chat");
    link(&target, &fixture.root.join("user/codex/agentctl-chat"));
    link(
        &fixture.root.join("gone"),
        &fixture.root.join("user/claude/agentctl-chat"),
    );
    let report = user_manager(&fixture).doctor(false).unwrap();
    assert_eq!(
        user_problems(&fixture),
        [(
            ".claude/skills/agentctl-chat".to_owned(),
            "broken-link".to_owned()
        )]
    );
    let detail = report["registry"][0]["detail"].as_str().unwrap();
    assert!(
        detail.contains("user-level") && detail.contains("user/claude/agentctl-chat"),
        "{detail}"
    );
}

#[test]
fn a_good_user_link_does_not_excuse_a_bad_team_path() {
    // A copy in the harness can shadow the user link, so doctor
    // still names it instead of calling the team clean.
    let fixture = team();
    bridge(&fixture);
    let target = skill(&fixture, "suite/skills/agentctl-chat", "agentctl-chat");
    link(&target, &fixture.root.join("user/codex/agentctl-chat"));
    link(&target, &fixture.root.join("user/claude/agentctl-chat"));
    let agents = fixture.root.join(".agents/skills/agentctl-chat");
    fs::create_dir_all(&agents).unwrap();
    fs::copy(target.join("SKILL.md"), agents.join("SKILL.md")).unwrap();
    assert_eq!(
        user_problems(&fixture),
        [(
            ".agents/skills/agentctl-chat".to_owned(),
            "not-a-link".to_owned()
        )]
    );
}
