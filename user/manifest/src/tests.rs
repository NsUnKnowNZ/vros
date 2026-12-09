use super::*;

const SAMPLE: &str = r#"
[[service]]
name = "client"
image = "bin/client"
reason = "test client"
capabilities = ["connect:devmgr"]
restart = "never"

[[service]]
name = "devmgr"
image = "bin/devmgr"
reason = "finds devices and starts their drivers"
capabilities = ["pci-root", "boot-archive", "spawn", "accept"]
restart = "always"
memory_mib = 64
processes = 16

[[driver]]
name = "blk-virtio"
image = "bin/blk-virtio"
pci = { vendor = 0x1af4, device = 0x1042 }
provides = "block"

[[driver]]
name = "input-ps2"
image = "bin/input-ps2"
legacy = "i8042"
provides = "input"
enabled = false
"#;

#[test]
fn parses_services_and_drivers() {
    let m = Manifest::parse(SAMPLE).unwrap();
    assert_eq!(m.service.len(), 2);
    let devmgr = &m.service[1];
    assert_eq!(devmgr.restart, Restart::Always);
    assert_eq!(devmgr.limits.memory_mib, 64);
    assert_eq!(devmgr.limits.processes, 16);
    assert_eq!(devmgr.limits.threads, 16);
    assert_eq!(devmgr.log_kib, 256);
    assert_eq!(m.service[0].restart, Restart::Never);
    assert_eq!(
        m.driver[0].pci,
        Some(PciMatch {
            vendor: 0x1AF4,
            device: 0x1042
        })
    );
    assert!(!m.driver[1].enabled);
    // The client connects to devmgr, so devmgr starts first.
    assert_eq!(m.start_order().unwrap(), [1, 0]);
}

#[test]
fn refuses_mistakes() {
    let typo = SAMPLE.replace("restart = \"never\"", "restrat = \"never\"");
    assert!(matches!(
        Manifest::parse(&typo),
        Err(ManifestError::Syntax(_))
    ));
    let unknown = SAMPLE.replace("connect:devmgr", "connect:nobody");
    assert_eq!(
        Manifest::parse(&unknown),
        Err(ManifestError::UnknownService("nobody".into()))
    );
    let cap = SAMPLE.replace("\"spawn\"", "\"root\"");
    assert_eq!(
        Manifest::parse(&cap),
        Err(ManifestError::UnknownCapability("root".into()))
    );
    let dup = SAMPLE.replace("name = \"client\"", "name = \"devmgr\"");
    assert_eq!(
        Manifest::parse(&dup),
        Err(ManifestError::Duplicate("devmgr".into()))
    );
    let cycle = SAMPLE.replace(
        "capabilities = [\"pci-root\"",
        "depends = [\"client\"]\ncapabilities = [\"pci-root\"",
    );
    assert_eq!(
        Manifest::parse(&cycle),
        Err(ManifestError::Cycle("client".into()))
    );
    let nodev = SAMPLE.replace("legacy = \"i8042\"", "legacy = \"floppy\"");
    assert_eq!(
        Manifest::parse(&nodev),
        Err(ManifestError::NoDevice("input-ps2".into()))
    );
    for bad in [
        "budget_us = 0, period_us = 1000",
        "budget_us = 2000, period_us = 1000",
    ] {
        let reserve = SAMPLE.replace(
            "provides = \"block\"",
            &format!("provides = \"block\"\nreserve = {{ {bad} }}"),
        );
        assert_eq!(
            Manifest::parse(&reserve),
            Err(ManifestError::BadReserve("blk-virtio".into()))
        );
    }
}

#[test]
fn service_reservations_are_checked() {
    let m10 = include_str!("../../../tools/m10/manifest.toml");
    let bad = m10.replace("budget_us = 2000", "budget_us = 20000");
    assert_eq!(
        Manifest::parse(&bad),
        Err(ManifestError::BadReserve("audio".into()))
    );
    // A reservation is one more handle passed at start.
    let m = Manifest::parse(m10).unwrap();
    let audio = m.service.iter().find(|s| s.name == "audio").unwrap();
    assert_eq!(passed_handles(audio), 2 + 2 + 1);
}

#[test]
fn driver_reservation_and_args() {
    let text = SAMPLE.replace(
        "provides = \"block\"",
        "provides = \"block\"\nargs = [\"--fast\"]\nreserve = { budget_us = 4000, period_us = 16667 }",
    );
    let m = Manifest::parse(&text).unwrap();
    assert_eq!(m.driver[0].args, ["--fast"]);
    assert_eq!(
        m.driver[0].reserve,
        Some(Reserve {
            budget_us: 4000,
            period_us: 16667
        })
    );
    assert_eq!(m.driver[1].reserve, None);
}

#[test]
fn m4_test_manifest_parses() {
    let m = Manifest::parse(include_str!("../../../tools/m4/manifest.toml")).unwrap();
    let names: Vec<&str> = m.service.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "fs", "devmgr", "m4check", "flaky", "crash", "once", "chatty"
        ]
    );
    let check = &m.service[2];
    assert!(check.shutdown_on_exit);
    assert_eq!(check.limits.memory_mib, 8);
    assert_eq!(m.service[6].log_kib, 1);
    let order = m.start_order().unwrap();
    let at = |i: usize| order.iter().position(|&o| o == i).unwrap();
    assert!(
        at(0) < at(2) && at(1) < at(2),
        "fs and devmgr start before m4check"
    );
    assert_eq!(m.driver[0].provides, "test");
}

#[test]
fn m5_manifests_parse() {
    for text in [
        include_str!("../../../tools/m5/manifest.toml"),
        include_str!("../../../tools/m5/shell.toml"),
    ] {
        let m = Manifest::parse(text).unwrap();
        assert!(m.service.iter().any(|s| s.shutdown_on_exit));
        assert_eq!(m.driver[0].name, "display");
        assert!(m.driver[0].reserve.is_some());
    }
}

#[test]
fn m6_manifest_parses() {
    let m = Manifest::parse(include_str!("../../../tools/m6/manifest.toml")).unwrap();
    let input = m.service.iter().find(|s| s.name == "input").unwrap();
    assert!(input.capabilities.iter().any(|c| c == "intent-mint"));
}

#[test]
fn default_manifest_parses() {
    let m = Manifest::parse(include_str!("../../../system/manifest.toml")).unwrap();
    let names: Vec<&str> = m.service.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        ["fs", "devmgr", "input", "net", "audio", "store", "shell"]
    );
    // Only the store may make installed programs runnable (M14, D1).
    let granted: Vec<&str> = m
        .service
        .iter()
        .filter(|s| s.capabilities.iter().any(|c| c == "exec-grant"))
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(granted, ["store"]);
    let drivers: Vec<&str> = m.driver.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(
        drivers,
        [
            "blk-virtio",
            "net-virtio",
            "input-virtio",
            "input-ps2",
            "usb-xhci",
            "usb-hid",
            "usb-storage",
            "display",
            "audio-hda"
        ]
    );
    assert!(m.driver[7].reserve.is_some(), "display");
    let audio = m.service.iter().find(|s| s.name == "audio").unwrap();
    assert_eq!(
        audio.reserve,
        Some(Reserve {
            budget_us: 2000,
            period_us: 10000
        })
    );
    assert!(m.service.iter().all(|s| !s.shutdown_on_exit));
}

#[test]
fn every_manifest_in_the_tree_parses() {
    let manifests = [
        include_str!("../../../system/manifest.toml"),
        include_str!("../../../tools/m4/manifest.toml"),
        include_str!("../../../tools/m5/manifest.toml"),
        include_str!("../../../tools/m5/shell.toml"),
        include_str!("../../../tools/m6/manifest.toml"),
        include_str!("../../../tools/m6/shell.toml"),
        include_str!("../../../tools/m7/manifest.toml"),
        include_str!("../../../tools/m8/manifest.toml"),
        include_str!("../../../tools/m9/manifest.toml"),
        include_str!("../../../tools/m10/manifest.toml"),
    ];
    for (i, text) in manifests.iter().enumerate() {
        if let Err(e) = Manifest::parse(text) {
            panic!("manifest {i}: {e:?}");
        }
    }
}

#[test]
fn too_many_capabilities_are_refused() {
    let caps: Vec<String> = (0..SPAWN_HANDLES_MAX - 1)
        .map(|_| String::from("\"boot-archive\""))
        .collect();
    let text = alloc::format!(
        "[[service]]\nname = \"a\"\nimage = \"bin/a\"\nreason = \"r\"\ncapabilities = [{}]\n",
        caps.join(", ")
    );
    assert_eq!(
        Manifest::parse(&text),
        Err(ManifestError::TooManyCapabilities("a".into()))
    );
}

#[test]
fn usb_drivers_match_interfaces() {
    let text = format!(
        "{SAMPLE}\n[[driver]]\nname = \"usb-xhci\"\nimage = \"bin/usb-xhci\"\npci = {{ vendor = 0x1b36, device = 0x000d }}\nbus = \"usb\"\nprovides = \"usb\"\n\n[[driver]]\nname = \"usb-storage\"\nimage = \"bin/usb-storage\"\nusb = {{ class = 8, subclass = 6, protocol = 0x50 }}\nprovides = \"block\"\n\n[[driver]]\nname = \"usb-hid\"\nimage = \"bin/usb-hid\"\nusb = {{ class = 3 }}\nprovides = \"input\"\n"
    );
    let m = Manifest::parse(&text).unwrap();
    let xhci = m.driver.iter().find(|d| d.name == "usb-xhci").unwrap();
    assert_eq!(xhci.bus.as_deref(), Some("usb"));
    let storage = m.driver.iter().find(|d| d.name == "usb-storage").unwrap();
    let usb = storage.usb.unwrap();
    assert!(usb.matches(8, 6, 0x50));
    assert!(!usb.matches(8, 6, 0x62));
    let hid = m
        .driver
        .iter()
        .find(|d| d.name == "usb-hid")
        .unwrap()
        .usb
        .unwrap();
    assert!(hid.matches(3, 1, 1) && hid.matches(3, 0, 0) && !hid.matches(8, 6, 0x50));
    // One kind of device per driver; only the USB bus.
    let both = text.replace(
        "usb = { class = 3 }",
        "usb = { class = 3 }\nlegacy = \"i8042\"",
    );
    assert_eq!(
        Manifest::parse(&both),
        Err(ManifestError::NoDevice("usb-hid".into()))
    );
    let bus = text.replace("bus = \"usb\"", "bus = \"firewire\"");
    assert_eq!(
        Manifest::parse(&bus),
        Err(ManifestError::NoDevice("usb-xhci".into()))
    );
}
