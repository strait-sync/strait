// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `strait init` and `strait config check`, end to end (CLI-3, CLI-11, CLI-12).

use super::*;

impl World {
    /// Runs `strait config check`, which leaves the configuration file, the data directory
    /// and every forge as they were.
    async fn config_check(&self) -> Output {
        let before = self.at_rest();
        let output = self.strait(&["config", "check"]).await;
        assert_eq!(self.at_rest(), before);
        assert_no_token_logged(&output);
        output
    }

    /// The configuration file, what the data directory holds, and the Forgejo's writes.
    fn at_rest(&self) -> (Vec<u8>, String, usize) {
        (
            std::fs::read(self.dir.join("strait.toml")).unwrap(),
            sh(
                &self.dir.join("data"),
                "find . -type f -exec sha256sum {} + | sort",
            ),
            self.forgejo_writes().len(),
        )
    }

    /// Checks the configuration, which is refused, and returns the lines that say why.
    async fn refused_by_check(&self) -> Vec<String> {
        let output = self.config_check().await;
        assert_eq!(output.status.code(), Some(1), "{}", logs(&output));
        assert_eq!(String::from_utf8_lossy(&output.stdout), "");
        problems(&output)
    }

    async fn accepted_by_check(&self) {
        let output = self.config_check().await;
        assert_success(&output);
        assert_eq!(problems(&output), [] as [String; 0]);
        let file = self.dir.join("strait.toml");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("{}: no problem found.\n", file.display())
        );
    }
}

/// What the command itself says, its logs aside.
fn problems(output: &Output) -> Vec<String> {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let said = stderr
        .lines()
        .filter_map(|line| line.strip_prefix("strait: "));
    said.map(str::to_string).collect()
}

/// CLI-A1 (part): what the file alone shows.
#[tokio::test(flavor = "multi_thread")]
async fn config_check_refuses_an_inline_token_and_a_codeberg_without_a_public_ceiling() {
    let world = World::new().await;
    world.accepted_by_check().await;

    let token_env = "token_env = \"STRAIT_TEST_FORGEJO_TOKEN\"";
    world.configure(token_env, &format!("token = \"{FORGEJO_TOKEN}\""));
    let refused = world.refused_by_check().await;
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(
        refused[0].contains("an inline `token` is refused"),
        "{refused:?}"
    );

    // No variable holds the token here, so that nothing asks the real Codeberg.
    world.configure(
        &format!("token = \"{FORGEJO_TOKEN}\""),
        "token_env = \"STRAIT_TEST_UNSET\"",
    );
    world.configure(&world.forgejo_url, "https://codeberg.org/");
    let org = "org = \"replicas\"";
    for ceiling in ["", "\nceiling = \"private\""] {
        world.configure(org, &format!("{org}{ceiling}\n#"));
        let refused = world.refused_by_check().await;
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert!(
            refused[0].contains("a Codeberg destination must set ceiling = \"public\""),
            "{refused:?}"
        );
        world.configure(&format!("{org}{ceiling}\n#"), org);
    }
    world.configure(org, &format!("{org}\nceiling = \"public\""));
    let refused = world.refused_by_check().await;
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(refused[0].contains("credentials.fj"), "{refused:?}");
}

/// CLI-A1 (part), GL-7: a GitLab destination's role against its ceiling, asked of the forge.
#[tokio::test(flavor = "multi_thread")]
async fn config_check_refuses_a_maintainer_under_a_looser_ceiling_than_private() {
    let lab = GitLab::serve().await;
    lab.set_level(MAINTAINER);
    let world = World::build(Setup {
        extra: r#"
            [syncs.main.destinations.lab]
            credential = "gl"
            org = "replicas"
            ceiling = "public"
        "#,
        syncs: &lab.instance(),
        ..Setup::default()
    })
    .await;
    let refused = world.refused_by_check().await;
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(
        refused[0].contains("syncs.main.destinations.lab")
            && refused[0].contains("an Owner of the organization, and its role is Maintainer"),
        "{refused:?}"
    );
    world.configure("ceiling = \"public\"", "ceiling = \"private\"");
    world.accepted_by_check().await;
    assert_eq!(lab.writes(), Vec::<String>::new());

    world.configure(
        "org = \"replicas\"\n            ceiling",
        "user = \"replicas\"\n            ceiling",
    );
    let refused = world.refused_by_check().await;
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(
        refused[0].contains("syncs.main.destinations.lab"),
        "{refused:?}"
    );
}

/// CLI-A2, ST-A6 (part): once a run recorded the keys, `config check` refuses to lose one,
/// every one of them at once, and takes an address that changed.
#[tokio::test(flavor = "multi_thread")]
async fn config_check_keeps_the_keys_a_run_recorded() {
    let world = World::new().await;
    assert_success(&world.run_once().await);
    world.accepted_by_check().await;

    let localhost = world.forgejo_url.replace("127.0.0.1", "localhost");
    assert_ne!(localhost, world.forgejo_url);
    world.configure(&world.forgejo_url, &localhost);
    world.accepted_by_check().await;
    world.configure(&localhost, &world.forgejo_url);

    let renamed_instance = [
        ("[instances.home]", "[instances.base]"),
        ("instance = \"home\"", "instance = \"base\""),
    ];
    let renamed_destination = [("destinations.home", "destinations.base")];
    for (forge, login, owner) in [
        (&world.forgejo, "elsewhere", Owner::organization(9, "")),
        (
            &world.github,
            "other",
            Owner::organization(2002, "O_kgDOAAAH0g"),
        ),
    ] {
        forge.owners.lock().unwrap().insert(login.into(), owner);
    }
    let other_namespace = [("org = \"replicas\"", "org = \"elsewhere\"")];
    let other_source = [("org = \"acme\"", "org = \"other\"")];
    for (edits, expected) in [
        (
            &renamed_instance[..],
            "configuration: instances.home: the state knows",
        ),
        (
            &renamed_destination,
            "configuration: syncs.main.destinations.home: the state knows",
        ),
        (
            &other_namespace,
            "syncs.main.destinations.home (org \"elsewhere\") isn't the namespace the state knows",
        ),
        (
            &other_source,
            "syncs.main.source (org \"other\") isn't the namespace the state knows",
        ),
    ] {
        for (from, to) in edits {
            world.configure(from, to);
        }
        let refused = world.refused_by_check().await;
        assert!(refused[0].starts_with(expected), "{refused:?}");
        for (from, to) in edits {
            world.configure(to, from);
        }
    }
    world.accepted_by_check().await;
}

/// A forge Strait only writes to is no source, nor one it only reads a destination. A run says
/// the same before it records anything, so that the file can be corrected.
#[tokio::test(flavor = "multi_thread")]
async fn config_check_refuses_a_forge_on_the_side_its_connector_doesnt_take() {
    let world = World::new().await;
    let source = "source = { credential = \"gh\", org = \"acme\" }";
    let swapped = "source = { credential = \"fj\", org = \"replicas\" }";
    let destination = "credential = \"fj\"\n";
    world.configure(source, swapped);
    world.configure(destination, "credential = \"gh\"\n");
    let expected = [
        "syncs.main.source: a \"forgejo\" instance is only a destination",
        "syncs.main.destinations.home: a \"github\" instance is only a source",
    ];
    assert_eq!(world.refused_by_check().await, expected);
    let output = world.run_once().await;
    assert_eq!(output.status.code(), Some(1));
    assert!(logs(&output).contains(expected[0]), "{}", logs(&output));

    world.configure(swapped, source);
    world.configure("credential = \"gh\"\n", destination);
    world.accepted_by_check().await;
    assert_success(&world.run_once().await);
}

/// CLI-3: the starter file is one the binary parses, and is never written over.
#[tokio::test(flavor = "multi_thread")]
async fn init_writes_a_starter_file_once() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("etc/strait/strait.toml");
    let strait = |arguments: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_strait"))
            .args(arguments)
            .arg("--config")
            .arg(&file)
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .output()
            .unwrap()
    };
    // It needs no data directory: here, nothing says where one would be.
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_strait"))
        .args(["init", "--config"])
        .arg(&file)
        .env_remove("HOME")
        .env_remove("XDG_STATE_HOME")
        .output()
        .unwrap();
    assert_success(&output);
    let said = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(said.contains(&file.display().to_string()), "{said}");
    assert!(!dir.path().join("data").exists());

    // An editor finds the schema of this release, where the repository publishes it.
    let written = std::fs::read_to_string(&file).unwrap();
    let schema = written
        .lines()
        .find_map(|line| line.strip_prefix("#:schema "));
    let published = schema
        .unwrap()
        .strip_prefix(concat!(
            "https://raw.githubusercontent.com/strait-sync/strait/v",
            env!("CARGO_PKG_VERSION"),
            "/"
        ))
        .unwrap();
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    assert!(repository.join(published).is_file(), "{published}");

    // As written, it only lacks its tokens.
    let output = strait(&["config", "check"]);
    assert_eq!(output.status.code(), Some(1), "{}", logs(&output));
    let refused = problems(&output);
    assert_eq!(refused.len(), 2, "{refused:?}");
    for (refused, credential) in refused.iter().zip(["github", "forgejo"]) {
        assert!(
            refused.contains(&format!("credentials.{credential}")),
            "{refused:?}"
        );
    }

    std::fs::write(&file, "# mine\n").unwrap();
    let output = strait(&["init"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        problems(&output),
        [format!(
            "configuration: {} exists already, and is left as it is",
            file.display()
        )]
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "# mine\n");
}
