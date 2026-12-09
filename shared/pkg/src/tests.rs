use super::*;
use alloc::vec;

const HELLO: &str = r#"
[package]
name = "hello"
version = "1.2.3"
description = "Says hello."
license = "MIT OR Apache-2.0"
source = "https://github.com/NsUnKnowNZ/vros"
commit = "abc123"
toolchain = "nightly-2026-11-01"

[[app]]
name = "hello"
description = "Prints a greeting."
image = "bin/hello"
permissions = ["display", "home"]
"#;

fn package_file(meta: &str, flags: u16) -> Vec<u8> {
    vros_archive::build(&[
        (PACKAGE_TOML, 0, meta.as_bytes()),
        ("bin/hello", flags, b"\x7fELF fake"),
    ])
    .unwrap()
}

fn whats(r: Result<impl fmt::Debug, Vec<Problem>>) -> Vec<String> {
    r.unwrap_err().into_iter().map(|p| p.what).collect()
}

#[test]
fn versions_and_requirements() {
    assert_eq!(Version::parse("1.2.3"), Some(Version(1, 2, 3)));
    for bad in [
        "", "1", "1.2", "1.2.3.4", "1.x.3", "-1.2.3", "1..3", "+1.2.3",
    ] {
        assert_eq!(Version::parse(bad), None, "{bad}");
    }
    assert_eq!(Version(1, 10, 0).to_string(), "1.10.0");
    assert!(Version(1, 10, 0) > Version(1, 9, 9));
    let v = Version(1, 2, 3);
    for (req, ok) in [
        ("*", true),
        ("1", true),
        ("2", false),
        ("1.2", true),
        ("1.3", false),
        ("1.2.3", true),
        ("1.2.4", false),
    ] {
        assert_eq!(Requirement::parse(req).unwrap().matches(v), ok, "{req}");
    }
    for bad in ["", "1.", "x", "1.2.3.4", "**", "1.*"] {
        assert!(Requirement::parse(bad).is_none(), "{bad}");
    }
}

#[test]
fn names() {
    assert!(valid_name("hello-2"));
    for bad in ["", "2hello", "Hello", "hel_lo", "-x", &"a".repeat(33)] {
        assert!(!valid_name(bad), "{bad}");
    }
    assert!(valid_name(&"a".repeat(32)));
}

#[test]
fn meta_reports_every_problem() {
    let m = Meta::parse(HELLO).unwrap();
    assert_eq!(m.version(), Version(1, 2, 3));
    assert_eq!(m.permissions(), vec!["display", "home"]);
    let bad = r#"
[package]
name = "Hello"
version = "1.2"
description = ""
license = ""
source = ""
commit = ""
toolchain = ""
[[app]]
name = "a"
description = ""
image = "/abs"
permissions = ["app", "teleport", "home", "home"]
[[app]]
name = "a"
description = ""
image = "x"
"#;
    let w = whats(Meta::parse(bad));
    assert_eq!(w.len(), 7, "{w:#?}");
    assert!(w[0].starts_with("name \"Hello\""));
    assert!(w[1].starts_with("version \"1.2\""));
    assert!(
        w.iter()
            .any(|s| s.contains("\"app\" is given to every app"))
    );
    assert!(
        w.iter()
            .any(|s| s.contains("unknown permission \"teleport\""))
    );
    assert!(w.iter().any(|s| s.contains("\"home\" asked for twice")));
    assert!(w.iter().any(|s| s.contains("listed twice")));
    assert!(w.iter().any(|s| s.contains("image \"/abs\" is not a path")));
    assert!(
        whats(Meta::parse(HELLO.split("[[app]]").next().unwrap()))[0].starts_with("no [[app]]")
    );
    // Unknown keys are errors.
    let extra = HELLO.replace("[[app]]", "colour = \"red\"\n[[app]]");
    assert!(whats(Meta::parse(&extra))[0].contains("colour"));
}

#[test]
fn package_checks_its_files() {
    let file = package_file(HELLO, vros_archive::EXECUTABLE);
    let p = Package::parse(&file).unwrap();
    assert_eq!(p.meta.package.name, "hello");
    assert_eq!(p.hash, package_hash(&file));
    assert_eq!(p.hash.len(), 64);
    let not_exec = package_file(HELLO, 0);
    assert!(whats(Package::parse(&not_exec))[0].contains("not marked executable"));
    let missing = package_file(
        &HELLO.replace("bin/hello", "bin/other"),
        vros_archive::EXECUTABLE,
    );
    assert!(whats(Package::parse(&missing))[0].contains("\"bin/other\" is not in the package"));
    assert!(whats(Package::parse(b"not an archive"))[0].contains("not a VROS archive"));
    let no_meta = vros_archive::build(&[("bin/hello", 1, b"x")]).unwrap();
    assert!(whats(Package::parse(&no_meta))[0].contains("missing"));
    // A directory called package.toml is not the file.
    let dir = vros_archive::build(&[("package.toml/x", 0, b"x")]).unwrap();
    assert!(Package::parse(&dir).is_err());
}

fn entry(name: &str, version: &str, perms: &[&str]) -> IndexEntry {
    let hash = package_hash(format!("{name}-{version}").as_bytes());
    IndexEntry {
        name: name.into(),
        version: version.into(),
        description: format!("{name} \"quoted\" \\ desc"),
        file: format!("{name}-{version}.vpkg"),
        size: 1234,
        blake3: hash,
        permissions: perms.iter().map(|s| s.to_string()).collect(),
    }
}

fn index() -> Index {
    Index {
        package: vec![
            entry("notes", "1.0.0", &["display", "home"]),
            entry("hello", "1.10.0", &["display", "network"]),
            entry("hello", "1.2.3", &["display"]),
            entry("hello", "2.0.0", &["display", "audio"]),
        ],
    }
}

#[test]
fn index_round_trips_sorted() {
    let i = index();
    let text = i.to_toml();
    let back = Index::parse(&text).unwrap();
    assert_eq!(back.package.len(), 4);
    let order: Vec<(&str, &str)> = back
        .package
        .iter()
        .map(|p| (p.name.as_str(), p.version.as_str()))
        .collect();
    assert_eq!(
        order,
        [
            ("hello", "1.2.3"),
            ("hello", "1.10.0"),
            ("hello", "2.0.0"),
            ("notes", "1.0.0")
        ]
    );
    // Same packages in any order give the same bytes.
    let mut shuffled = i.clone();
    shuffled.package.reverse();
    assert_eq!(shuffled.to_toml(), text);
    assert_eq!(back.to_toml(), text);
    assert_eq!(back.package[0].description, "hello \"quoted\" \\ desc");

    assert_eq!(
        i.newest("hello", Requirement::parse("*").unwrap())
            .unwrap()
            .version,
        "2.0.0"
    );
    assert_eq!(
        i.newest("hello", Requirement::parse("1").unwrap())
            .unwrap()
            .version,
        "1.10.0"
    );
    assert!(
        i.newest("hello", Requirement::parse("3").unwrap())
            .is_none()
    );
    assert!(
        i.newest("other", Requirement::parse("*").unwrap())
            .is_none()
    );
}

#[test]
fn index_reports_problems() {
    let mut i = index();
    i.package.push(entry("notes", "1.0.0", &["spawn"]));
    i.package[0].blake3 = "XYZ".into();
    i.package[1].file = "../escape".into();
    i.package[2].permissions.push("boot-archive".into());
    let w = whats(Index::parse(&i.to_toml()));
    assert_eq!(w.len(), 4, "{w:#?}");
}

#[test]
fn rfc8032_vector_and_index_signatures() {
    // RFC 8032 section 7.1, test 1 (empty message).
    let seed = unhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
    let seed: [u8; 32] = seed.try_into().unwrap();
    let key = public_key(&seed);
    assert_eq!(
        hex(&key),
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
    );
    let sig = sign_index(b"", &seed);
    assert_eq!(
        hex(&sig),
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
    );
    assert!(verify_index(b"", &sig, &key));

    let text = index().to_toml();
    let sig = sign_index(text.as_bytes(), &seed);
    assert!(verify_index(text.as_bytes(), &sig, &key));
    let mut changed = text.clone().into_bytes();
    changed[10] ^= 1;
    assert!(!verify_index(&changed, &sig, &key));
    let mut bad = sig;
    bad[0] ^= 1;
    assert!(!verify_index(text.as_bytes(), &bad, &key));
    assert!(!verify_index(text.as_bytes(), &sig[..63], &key));
    let other = public_key(&[7; 32]);
    assert!(!verify_index(text.as_bytes(), &sig, &other));
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn system_config() {
    let c = SystemConfig::parse("[packages]\nhello = \"1\"\nnotes = \"*\"\n").unwrap();
    assert_eq!(c.system.keep, 5);
    assert_eq!(c.packages.len(), 2);
    assert_eq!(SystemConfig::parse(&c.to_toml()).unwrap(), c);
    assert_eq!(SystemConfig::parse("").unwrap(), SystemConfig::default());
    let w = whats(SystemConfig::parse(
        "[system]\nkeep = 0\n[packages]\nBad = \"*\"\nok = \"1.x\"\n",
    ));
    assert_eq!(w.len(), 3, "{w:#?}");
}

fn config(pairs: &[(&str, &str)]) -> SystemConfig {
    SystemConfig {
        system: SystemSettings::default(),
        packages: pairs
            .iter()
            .map(|(n, r)| (n.to_string(), r.to_string()))
            .collect(),
    }
}

#[test]
fn resolve_new_packages_need_approval_and_fetch() {
    let i = index();
    let plan = resolve(
        &config(&[("hello", "1"), ("notes", "*")]),
        &i,
        &Lock::default(),
        false,
        &|_| false,
    )
    .unwrap();
    assert_eq!(plan.fetch.len(), 2);
    assert_eq!(
        plan.to_approve,
        vec![
            ("hello".into(), vec!["display".into(), "network".into()]),
            ("notes".into(), vec!["display".into(), "home".into()]),
        ]
    );
    assert_eq!(plan.changed[0], ("hello".into(), None, Version(1, 10, 0)));
    assert!(plan.removed.is_empty());
    let lock = &plan.lock;
    assert_eq!(Lock::parse(&lock.to_toml()).unwrap(), *lock);
    // Already in the store: nothing to fetch.
    let entries: Vec<String> = lock.package.iter().map(Locked::entry).collect();
    let again = resolve(
        &config(&[("hello", "1"), ("notes", "*")]),
        &i,
        &Lock::default(),
        false,
        &|e| entries.iter().any(|x| x == e),
    )
    .unwrap();
    assert!(again.fetch.is_empty());
}

#[test]
fn resolve_keeps_pins_upgrades_and_removes() {
    let i = index();
    let current = Lock {
        package: vec![
            Locked {
                name: "hello".into(),
                version: "1.2.3".into(),
                blake3: package_hash(b"hello-1.2.3"),
                permissions: vec!["display".into()],
                unsigned: false,
            },
            Locked {
                name: "notes".into(),
                version: "1.0.0".into(),
                blake3: package_hash(b"notes-1.0.0"),
                permissions: vec!["display".into(), "home".into()],
                unsigned: true,
            },
        ],
    };
    // Same config, no upgrade: nothing changes, nothing to approve.
    let same = resolve(
        &config(&[("hello", "1"), ("notes", "*")]),
        &i,
        &current,
        false,
        &|_| true,
    )
    .unwrap();
    assert_eq!(same.lock, current);
    assert!(same.to_approve.is_empty() && same.changed.is_empty() && same.removed.is_empty());

    // Upgrade within "1": 1.10.0 asks for network as well.
    let up = resolve(
        &config(&[("hello", "1"), ("notes", "*")]),
        &i,
        &current,
        true,
        &|_| true,
    )
    .unwrap();
    assert_eq!(
        up.to_approve,
        vec![("hello".into(), vec!["network".into()])]
    );
    assert_eq!(
        up.changed,
        vec![("hello".into(), Some(Version(1, 2, 3)), Version(1, 10, 0))]
    );
    assert!(
        !up.lock.get("notes").unwrap().unsigned,
        "upgraded from the signed index"
    );

    // The requirement moves past the pin: resolved again without --upgrade.
    let two = resolve(&config(&[("hello", "2")]), &i, &current, false, &|_| true).unwrap();
    assert_eq!(two.lock.get("hello").unwrap().version, "2.0.0");
    assert_eq!(two.removed, vec!["notes".to_string()]);
    assert_eq!(two.to_approve, vec![("hello".into(), vec!["audio".into()])]);

    // Nothing in the index matches.
    let w = whats(resolve(
        &config(&[("hello", "3"), ("ghost", "*")]),
        &i,
        &current,
        false,
        &|_| true,
    ));
    assert_eq!(w.len(), 2);
}

#[test]
fn lock_problems_and_unsigned_round_trip() {
    let l = Lock {
        package: vec![Locked {
            name: "x".into(),
            version: "0.1.0".into(),
            blake3: "a".repeat(64),
            permissions: vec![],
            unsigned: true,
        }],
    };
    let text = l.to_toml();
    assert!(text.contains("unsigned = true"));
    assert_eq!(Lock::parse(&text).unwrap(), l);
    let mut twice = l.clone();
    twice.package.push(l.package[0].clone());
    assert!(whats(Lock::parse(&twice.to_toml()))[0].contains("listed twice"));
}

#[test]
fn gc_and_current() {
    let a = Locked {
        name: "a".into(),
        version: "1.0.0".into(),
        blake3: "1".repeat(64),
        permissions: vec![],
        unsigned: false,
    };
    let b = Locked {
        name: "b".into(),
        blake3: "2".repeat(64),
        ..a.clone()
    };
    assert_eq!(a.entry(), format!("{}-a-1.0.0", "1".repeat(64)));
    let entries = vec![a.entry(), b.entry(), "junk".to_string()];
    let kept = [Lock {
        package: vec![a.clone()],
    }];
    assert_eq!(unused(&entries, &kept), vec![&entries[1], &entries[2]]);
    assert_eq!(parse_current("12\n"), Some(12));
    for bad in ["", "0", "x", "-1"] {
        assert_eq!(parse_current(bad), None);
    }
}

#[test]
fn template_gets_commit_and_toolchain() {
    let template = HELLO
        .replace("commit = \"abc123\"\n", "")
        .replace("toolchain = \"nightly-2026-11-01\"\n", "");
    let m = Meta::from_template(&template, "deadbeef", "nightly-2026-12-01").unwrap();
    assert_eq!(m.package.commit, "deadbeef");
    assert_eq!(m.package.toolchain, "nightly-2026-12-01");
    assert_eq!(Meta::parse(&m.to_toml()).unwrap(), m);
    // A template naming the commit itself is refused.
    assert!(Meta::from_template(HELLO, "x", "y").is_err());
    assert_eq!(
        Meta::parse(HELLO).unwrap().to_toml(),
        Meta::parse(&Meta::parse(HELLO).unwrap().to_toml())
            .unwrap()
            .to_toml()
    );
}

#[test]
fn the_base_package_needs_no_app() {
    let base = HELLO
        .split("[[app]]")
        .next()
        .unwrap()
        .replace("name = \"hello\"", "name = \"vros-base\"");
    assert!(Meta::parse(&base).is_ok());
}
