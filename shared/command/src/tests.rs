use super::*;
use alloc::string::ToString;
use alloc::vec;

fn round_trip(line: &str) -> Command {
    let c = Command::parse(line).unwrap_or_else(|e| panic!("{line}: {e}"));
    assert_eq!(c.to_string(), line, "canonical form");
    assert_eq!(Command::parse(&c.to_string()).unwrap(), c);
    c
}

#[test]
fn every_form_round_trips() {
    for line in [
        "vros task new",
        "vros task switch 2",
        "vros task stop 2",
        "vros task limit 3 --cpu 25%",
        "vros run hog",
        "vros run hog --task 2",
        "vros run edit --task 1 -- notes.txt",
        "vros run edit -- a b",
        "vros proc stop task2/hog",
        "vros proc pause task2/hog#2",
        "vros proc resume pid:413",
        "vros proc why task1/term",
        "vros proc log task2/hog",
        "vros proc limit task2/hog --cpu 10%",
        "vros proc limit pid:7 --cpu 12.5%",
        "vros proc limit task1/web --memory 256M",
        "vros proc limit task1/web --memory none",
        "vros proc limit task1/web --cpu none",
        "vros proc limit task1/web --handles 512",
        "vros task limit 2 --processes 16",
        "vros task limit 2 --threads none",
        "vros proc pin task2/hog --cpus 0-1,3",
        "vros proc class task2/hog background",
        "vros proc class task2/hog fair",
        "vros ps",
        "vros svc list",
        "vros svc on net",
        "vros svc off display",
        "vros svc log fs",
        "vros net",
        "vros audio",
        "vros audio volume master 80%",
        "vros audio volume player/music 0%",
        "vros copy /media/stick/data.bin /volume/home/data.bin",
        "vros clip",
        "vros welcome",
        "vros clip clear",
        "vros clock",
        "vros clock offset +02:00",
        "vros clock offset -03:30",
        "vros notify the download is done",
        "vros notifications",
        "vros lock",
        "vros lock after 10",
        "vros password",
        "vros password --off",
    ] {
        round_trip(line);
    }
}

#[test]
fn values_are_parsed() {
    assert_eq!(
        round_trip("vros proc limit task2/hog --cpu 10%"),
        Command::Limit {
            target: Target::App {
                task: 2,
                name: "hog".into(),
                nth: 1
            },
            limit: Limit::Cpu(100)
        }
    );
    assert_eq!(
        round_trip("vros audio volume m10tone/tone 50%"),
        Command::AudioVolume {
            target: "m10tone/tone".into(),
            percent: 50
        }
    );
    assert!(Command::parse("vros audio volume master 101%").is_err());
    assert!(Command::parse("vros copy media/a /b").is_err());
    assert!(Command::parse("vros copy /a").is_err());
    assert!(Command::parse("vros audio loud").is_err());
    assert_eq!(round_trip("vros display"), Command::Display);
    assert_eq!(
        round_trip("vros display 1 scale 1.25"),
        Command::DisplayScale {
            output: 1,
            scale_milli: 1250
        }
    );
    assert_eq!(
        round_trip("vros display 1 mode 1920x1080@60"),
        Command::DisplayMode {
            output: 1,
            width: 1920,
            height: 1080,
            refresh_mhz: Some(60_000)
        }
    );
    assert_eq!(
        round_trip("vros display 0 mode 2560x1440"),
        Command::DisplayMode {
            output: 0,
            width: 2560,
            height: 1440,
            refresh_mhz: None
        }
    );
    round_trip("vros display 1 scale 2");
    round_trip("vros display 0 mode 2560x1440@74.999");
    assert!(Command::parse("vros display 1 scale 1.27").is_err());
    assert!(Command::parse("vros display 1 scale 3.5").is_err());
    assert!(Command::parse("vros display one scale 1.5").is_err());
    assert!(Command::parse("vros display 1 mode big").is_err());
    assert_eq!(round_trip("vros theme list"), Command::ThemeList);
    assert_eq!(round_trip("vros settings"), Command::Settings);
    assert_eq!(round_trip("vros close"), Command::Close(None));
    assert_eq!(
        round_trip("vros close task1/settings"),
        Command::Close(Some(Target::App {
            task: 1,
            name: "settings".into(),
            nth: 1
        }))
    );
    assert!(Command::parse("vros close settings").is_err());
    assert!(Command::Settings.is_query());
    assert_eq!(
        round_trip("vros theme check /media/stick/paper"),
        Command::ThemeCheck("/media/stick/paper".into())
    );
    assert_eq!(
        round_trip("vros theme install /volume/home/paper"),
        Command::ThemeInstall("/volume/home/paper".into())
    );
    assert_eq!(
        round_trip("vros theme use paper"),
        Command::ThemeUse("paper".into())
    );
    assert!(Command::parse("vros theme use ../x").is_err());
    assert!(Command::parse("vros theme install paper").is_err());
    assert!(Command::parse("vros theme paint").is_err());
    // Packages (M14).
    assert_eq!(
        round_trip("vros install notes hello@1.2 --from /media/stick/repo"),
        Command::Pkg(PkgChange {
            verb: PkgVerb::Install(vec!["notes".into(), "hello@1.2".into()]),
            from: Some("/media/stick/repo".into()),
            unsigned: false,
        })
    );
    round_trip("vros install notes --from /volume/home/pkgs --unsigned");
    round_trip("vros install notes --from http://10.0.2.2:8080/repo");
    round_trip("vros remove notes hello");
    round_trip("vros apply");
    round_trip("vros apply --from /media/stick/repo");
    round_trip("vros upgrade --from http://10.0.2.2:8080");
    assert_eq!(round_trip("vros approve"), Command::Approve);
    assert_eq!(round_trip("vros generations"), Command::Generations);
    assert!(Command::Generations.is_query());
    assert_eq!(round_trip("vros rollback"), Command::Rollback(None));
    assert_eq!(round_trip("vros rollback 2"), Command::Rollback(Some(2)));
    assert_eq!(round_trip("vros gc"), Command::Gc);
    assert_eq!(
        round_trip("vros exec notes add buy milk"),
        Command::Exec {
            app: "notes".into(),
            args: vec!["add".into(), "buy".into(), "milk".into()]
        }
    );
    round_trip("vros exec hello");
    for bad in [
        "vros install",
        "vros install Notes",
        "vros install notes@x",
        "vros install notes --from repo",
        "vros install notes --from https://x/repo",
        "vros remove notes@1",
        "vros remove notes --from /x",
        "vros upgrade --unsigned",
        "vros apply notes",
        "vros install --from /x notes",
        "vros rollback 0",
        "vros rollback two",
        "vros exec",
        "vros approve now",
    ] {
        assert!(Command::parse(bad).is_err(), "{bad}");
    }
    assert_eq!(parse_cpus("0-1,3"), Some(0b1011));
    assert_eq!(print_cpus(0b1011), "0-1,3");
    assert_eq!(print_cpus(1 << 63 | 1), "0,63");
    // Extra spaces are fine; the printed form is canonical.
    assert_eq!(
        Command::parse("  vros   task  stop   2 ").unwrap(),
        Command::TaskStop(2)
    );
}

#[test]
fn errors_say_where() {
    let e = |l: &str| Command::parse(l).unwrap_err();
    assert_eq!(e("ls").word, 0);
    assert_eq!(e("vros fly").word, 1);
    assert_eq!(e("vros task stop 0").word, 3);
    assert_eq!(e("vros proc limit task2/hog --cpu ten").word, 5);
    assert_eq!(e("vros proc limit task2/hog --cpu 0%").word, 5);
    assert_eq!(e("vros proc stop hog").word, 3);
    assert_eq!(e("vros proc stop task2/hog extra").word, 4);
    assert_eq!(e("vros proc pin task2/hog --cpus 9-2").word, 5);
    assert!(e("vros proc limit task2/hog").message.contains("--cpu"));
    assert_eq!(e("vros proc limit task2/hog --cpu 1.25%").word, 5);
    assert_eq!(e("vros proc limit task2/hog --memory 256").word, 5);
    assert_eq!(e("vros proc limit task2/hog --memory 0M").word, 5);
    assert_eq!(e("vros proc limit task2/hog --handles 0").word, 5);
    assert_eq!(e("vros proc limit task2/hog --speed 3").word, 4);
    assert_eq!(
        Command::parse("vros proc limit task2/hog --memory 2G")
            .unwrap()
            .to_string(),
        "vros proc limit task2/hog --memory 2048M"
    );
}
