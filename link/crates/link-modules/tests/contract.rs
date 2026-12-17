//! The contract test: every module against the shared interface, and the one
//! ownership table against everything `link-proto` and `link-input` define.
//!
//! - Every stream kind, link ALPN, input-stream opening and control-message class has
//!   exactly one owner, a module or the shared core; every module owns something.
//! - Every module implementation reports the id it is filed under, runs as exactly one
//!   instance per transport, and goes through the same lifecycle: start, switch off and
//!   on, stop, start again, and is disposed once when the set stops.

mod support;

use std::collections::{BTreeMap, BTreeSet};

use link_modules::{
    Health, InputOpenKind, ModuleId, ModuleSet, Owner, TransportKind,
    module::{
        ALL_CLASSES, all_alpns, all_stream_kinds, owner_of_class, owner_of_conn, owner_of_input,
        owner_of_stream,
    },
};
use link_proto::StreamKind;
use support::*;

/// Everything each module owns, from the table.
fn owned_by_module() -> BTreeMap<ModuleId, Vec<String>> {
    let mut by: BTreeMap<ModuleId, Vec<String>> = BTreeMap::new();
    for k in all_stream_kinds() {
        if let Owner::Module(m) = owner_of_stream(k) {
            by.entry(m).or_default().push(format!("stream {k:?}"));
        }
    }
    for a in all_alpns() {
        if let Some(Owner::Module(m)) = owner_of_conn(a) {
            by.entry(m)
                .or_default()
                .push(format!("connection {}", String::from_utf8_lossy(a)));
        }
    }
    for o in InputOpenKind::ALL {
        by.entry(owner_of_input(o))
            .or_default()
            .push(format!("input opening {o:?}"));
    }
    for c in ALL_CLASSES {
        if let Owner::Module(m) = owner_of_class(c) {
            by.entry(m).or_default().push(format!("messages {c:?}"));
        }
    }
    by
}

#[test]
fn every_stream_kind_alpn_opening_and_message_has_one_owner() {
    // Every kind link-proto knows (by its own byte table), and no gaps in it.
    let kinds = all_stream_kinds();
    assert_eq!(
        kinds.len(),
        10,
        "a new stream kind needs an owner in module.rs"
    );
    for (i, k) in kinds.iter().enumerate() {
        assert_eq!(*k as u8 as usize, i, "stream kind numbers have no gaps");
    }
    // The core keeps the link's own control stream and the two kinds nothing opens.
    let core: Vec<StreamKind> = kinds
        .iter()
        .copied()
        .filter(|k| owner_of_stream(*k) == Owner::Core)
        .collect();
    assert_eq!(
        core,
        vec![StreamKind::Control, StreamKind::Job, StreamKind::Update]
    );

    // Every ALPN has an owner; the link and pairing are the core's.
    for a in all_alpns() {
        assert!(
            owner_of_conn(a).is_some(),
            "{} has an owner",
            String::from_utf8_lossy(a)
        );
    }
    assert_eq!(owner_of_conn(link_proto::ALPN), Some(Owner::Core));
    assert_eq!(owner_of_conn(link_proto::PAIR_ALPN), Some(Owner::Core));
    assert_eq!(owner_of_conn(b"someone-else/1"), None);
    let unique: BTreeSet<&[u8]> = all_alpns().into_iter().collect();
    assert_eq!(unique.len(), all_alpns().len(), "ALPNs are all different");

    // Input openings belong to keyboard and mouse, the clipboard or file sharing.
    for o in InputOpenKind::ALL {
        assert!(matches!(
            owner_of_input(o),
            ModuleId::Input | ModuleId::Clipboard | ModuleId::Files
        ));
    }
    let unique: BTreeSet<InputOpenKind> = InputOpenKind::ALL.into_iter().collect();
    assert_eq!(unique.len(), InputOpenKind::ALL.len());

    // Message classes: listed once each; jobs own theirs, the core the rest.
    let unique: BTreeSet<String> = ALL_CLASSES.iter().map(|c| format!("{c:?}")).collect();
    assert_eq!(unique.len(), ALL_CLASSES.len());

    // Every module owns something, and only modules that exist own anything.
    let by = owned_by_module();
    for m in ModuleId::ALL {
        assert!(
            by.get(&m).is_some_and(|v| !v.is_empty()),
            "{m} owns something"
        );
    }
    assert_eq!(by.len(), ModuleId::ALL.len());
}

#[test]
fn the_layout_has_the_owners_modules() {
    let tags: Vec<&str> = ModuleId::ALL.iter().map(|m| m.tag()).collect();
    for want in [
        "input",
        "files",
        "screen",
        "camera-mic",
        "clipboard",
        "jobs",
        "project-sync",
    ] {
        assert!(tags.contains(&want), "module {want}");
    }
    assert_eq!(
        TransportKind::ALL.map(|t| t.tag()),
        ["local", "internet"],
        "the two transports"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_module_keeps_the_interface_on_both_transports() {
    let dir = test_dir("contract");
    let n = node("Contract", &key("contract-node"), &dir).await;
    let (modules, recs) = all_modules();
    for m in &modules {
        assert!(ModuleId::ALL.contains(&m.id()));
    }
    let ids: BTreeSet<ModuleId> = modules.iter().map(|m| m.id()).collect();
    assert_eq!(
        ids.len(),
        ModuleId::ALL.len(),
        "one implementation per module"
    );

    let set = ModuleSet::new(link_modules::Links::new(n.clone()), modules);
    assert_eq!(
        set.health().len(),
        ModuleId::ALL.len() * 2,
        "one instance per transport"
    );
    for m in ModuleId::ALL {
        let (l, i) = (
            set.instance(m, TransportKind::Local).unwrap(),
            set.instance(m, TransportKind::Internet).unwrap(),
        );
        assert!(!std::sync::Arc::ptr_eq(l, i), "{m}: two separate instances");
        assert_eq!((l.module(), l.transport()), (m, TransportKind::Local));
        assert_eq!((i.module(), i.transport()), (m, TransportKind::Internet));
        assert_eq!(l.health(), Health::Stopped);
    }

    set.start();
    for r in set.health() {
        assert_eq!(
            r.health,
            Health::Running,
            "{} on {} starts",
            r.module,
            r.transport
        );
        assert!(r.enabled);
        assert_eq!(r.faults, 0);
    }
    for m in ModuleId::ALL {
        for t in TransportKind::ALL {
            let inst = set.instance(m, t).unwrap();
            inst.set_enabled(false);
            assert_eq!(inst.health(), Health::Disabled, "{m} on {t} switched off");
            assert!(!inst.is_live());
            // Its twin on the other transport is untouched.
            assert!(set.instance(m, t.other()).unwrap().is_live());
            inst.set_enabled(true);
            assert!(inst.is_live(), "{m} on {t} back on");
            inst.stop();
            assert_eq!(inst.health(), Health::Stopped);
            assert!(inst.restart(), "{m} on {t} starts again");
            assert!(inst.is_live());
        }
    }
    for m in ModuleId::ALL {
        assert!(!*recs.get(m).closed.lock().unwrap());
    }
    set.stop();
    for m in ModuleId::ALL {
        assert!(*recs.get(m).closed.lock().unwrap(), "{m} disposed");
    }
    for r in set.health() {
        assert_eq!(r.health, Health::Stopped);
    }
    n.shutdown().await;
}
