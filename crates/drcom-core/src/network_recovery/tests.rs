//! Exercise the real journal and lock with an in-memory network and a new
//! directory per test. Never enumerate host adapters or change process env.
use super::*;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy)]
enum Outcome {
    Success,
    Denied,
    DnsFailed,
    Offline,
    Removed,
    Ignored,
}

struct Fixture {
    dir: PathBuf,
    target: Target,
    live: RefCell<Snapshot>,
    outcome: Cell<Outcome>,
    removed: Cell<bool>,
    writes: Cell<u32>,
}
impl Fixture {
    fn new() -> Self {
        static ID: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "drcom-recovery-test-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        assert!(!dir.exists());
        Self {
            dir,
            target: Target {
                device: "en0".into(),
                mac: 0x123456789abc,
                profile: "Ethernet (LAN)".into(),
            },
            live: RefCell::new(Snapshot {
                v4: V4::automatic(),
                v6: V6 {
                    mode: V6Mode::Manual,
                    addresses: vec![("2001:db8::4".parse().unwrap(), 64)],
                    gateway: Some("2001:db8::1".parse().unwrap()),
                    dns: vec!["2001:db8::8".parse().unwrap()],
                    manual_dns: true,
                },
            }),
            outcome: Cell::new(Outcome::Success),
            removed: Cell::new(false),
            writes: Cell::new(0),
        }
    }
    fn change(&self, op: Change<'_>) -> Result<(), String> {
        transaction(self, &self.dir, self.target.clone(), op).map(|_| ())
    }
    fn record(&self) -> Backup {
        load(&self.target.file(&self.dir)).unwrap().unwrap()
    }
    fn restore(&self) -> Result<(), String> {
        self.outcome.set(Outcome::Success);
        self.removed.set(false);
        self.change(Change::Restore(RestoreMode::Previous))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
impl Backend for Fixture {
    fn read(&self, _: &Target) -> Result<Snapshot, String> {
        if self.removed.get() {
            Err("adapter removed".into())
        } else {
            Ok(self.live.borrow().clone())
        }
    }
    fn write(&self, target: &Target, old: &Snapshot, new: &Snapshot) -> Result<(), String> {
        assert_eq!(target, &self.target);
        let journal = self.record();
        assert!(journal.pending);
        assert_eq!(&journal.requested, new);
        assert_eq!(&*self.live.borrow(), old);
        self.writes.set(self.writes.get() + 1);
        match self.outcome.get() {
            Outcome::Denied => return Err("authorization denied".into()),
            Outcome::Ignored => return Ok(()),
            Outcome::DnsFailed => {
                let mut partial = new.clone();
                partial.v4.dns.clone_from(&old.v4.dns);
                partial.v4.manual_dns = old.v4.manual_dns;
                self.live.replace(partial);
                return Err("DNS failed".into());
            }
            Outcome::Removed => self.removed.set(true),
            _ => {}
        }
        self.live.replace(new.clone());
        Ok(())
    }
    fn verify_active(&self, _: &Target, new: &Snapshot) -> Result<(), String> {
        assert_eq!(new, &*self.live.borrow());
        if matches!(self.outcome.get(), Outcome::Offline) {
            Err("address unavailable".into())
        } else {
            Ok(())
        }
    }
}
fn manual() -> Configuration {
    Configuration::parse("192.0.2.5", "255.255.255.0", "192.0.2.1", "192.0.2.53").unwrap()
}

#[test]
fn static_and_previous_restore_dhcp_preserving_manual_resolver_order() {
    let f = Fixture::new();
    f.live.borrow_mut().v4.manual_dns = true;
    f.live.borrow_mut().v4.dns = vec!["192.0.2.8".parse().unwrap(), "192.0.2.7".parse().unwrap()];
    let before = f.live.borrow().clone();
    f.change(Change::Static(&manual())).unwrap();
    assert_eq!(f.record().before, before);
    assert!(!f.record().pending);
    assert!(!f.live.borrow().v4.dhcp);
    assert_eq!(f.live.borrow().v4.dns.len(), 1);
    f.restore().unwrap();
    assert_eq!(*f.live.borrow(), before);
    assert!(!f.record().pending);
}

#[test]
fn automatic_clears_both_static_addresses_and_manual_dns_and_can_be_undone() {
    let f = Fixture::new();
    f.change(Change::Static(&manual())).unwrap();
    f.live
        .borrow_mut()
        .v4
        .addresses
        .push((Ipv4Addr::new(192, 0, 2, 6), 24));
    let before = f.live.borrow().clone();
    f.change(Change::Restore(RestoreMode::Automatic)).unwrap();
    assert_eq!(f.live.borrow().v4, V4::automatic());
    f.restore().unwrap();
    assert_eq!(*f.live.borrow(), before);
}

#[test]
fn ipv6_original_survives_unrelated_ipv4_edit_and_repeated_disable() {
    let f = Fixture::new();
    let initial = f.live.borrow().v6.clone();
    for _ in 0..2 {
        f.change(Change::Toggle(true)).unwrap();
        assert_eq!(f.record().original_ipv6.as_ref(), Some(&initial));
    }
    f.change(Change::Static(&manual())).unwrap();
    let ipv4 = f.live.borrow().v4.clone();
    f.change(Change::Restore(RestoreMode::Ipv6)).unwrap();
    assert_eq!(f.live.borrow().v6, initial);
    assert_eq!(f.live.borrow().v4, ipv4);
    assert!(f.record().original_ipv6.is_none());
}

#[test]
fn never_guesses_automatic_ipv6_when_disabled_before_first_run() {
    let f = Fixture::new();
    f.live.borrow_mut().v6 = V6::bare(V6Mode::Disabled);
    assert!(f.change(Change::Toggle(false)).is_err());
    assert_eq!(f.writes.get(), 0);
}

#[test]
fn refusal_preserves_last_good_backup() {
    let f = Fixture::new();
    f.change(Change::Static(&manual())).unwrap();
    let good = f.record();
    f.outcome.set(Outcome::Denied);
    assert!(f.change(Change::Toggle(true)).is_err());
    assert_eq!(f.record(), good);
    f.restore().unwrap();
    assert_eq!(f.live.borrow().v4, V4::automatic());
}

#[test]
fn partial_or_unverified_write_blocks_further_edits_until_recovery() {
    for outcome in [
        Outcome::DnsFailed,
        Outcome::Offline,
        Outcome::Removed,
        Outcome::Ignored,
    ] {
        let f = Fixture::new();
        f.outcome.set(outcome);
        assert!(f.change(Change::Static(&manual())).is_err());
        let record = f.record();
        assert!(record.pending);
        assert!(f.change(Change::Toggle(true)).is_err());
        assert_eq!(f.record(), record);
        assert_eq!(f.writes.get(), 1);
        f.restore().unwrap();
        assert_eq!(f.live.borrow().v4, V4::automatic());
        assert!(!f.record().pending);
    }
}

#[test]
fn changed_settings_replacement_hardware_or_profile_never_receive_an_undo() {
    let f = Fixture::new();
    f.change(Change::Static(&manual())).unwrap();
    f.live.borrow_mut().v4.dns.clear();
    assert!(f.restore().is_err());
    for other in [
        Target {
            mac: 0x111111111111,
            ..f.target.clone()
        },
        Target {
            profile: "Guest".into(),
            ..f.target.clone()
        },
    ] {
        assert!(transaction(&f, &f.dir, other, Change::Restore(RestoreMode::Previous)).is_err());
    }
    assert_eq!(f.writes.get(), 1);
}

#[test]
fn corrupt_or_misnamed_record_and_invalid_snapshot_block_writes() {
    let f = Fixture::new();
    f.live.borrow_mut().v6.addresses[0].1 = 129;
    assert!(f.change(Change::Static(&manual())).is_err());
    assert_eq!(f.writes.get(), 0);
    f.live.borrow_mut().v6.addresses[0].1 = 64;
    f.change(Change::Static(&manual())).unwrap();
    let mut forged = f.record();
    forged.target.mac += 1;
    let file = f.target.file(&f.dir);
    store(&file, &forged).unwrap();
    assert!(f.restore().is_err());
    fs::write(&file, b"damaged").unwrap();
    assert!(records(&f.dir).is_err());
    assert!(f.change(Change::Toggle(true)).is_err());
    assert_eq!(f.writes.get(), 1);
}

#[test]
fn after_crash_only_recover_configurations_matching_a_known_stage() {
    let f = Fixture::new();
    f.change(Change::Static(&manual())).unwrap();
    let mut pending = f.record();
    pending.pending = true;
    pending.applying_from = Some(pending.before.clone());
    pending.observed = None;
    store(&f.target.file(&f.dir), &pending).unwrap();
    f.live.borrow_mut().v4.dns = vec!["192.0.2.55".parse().unwrap()];
    assert!(f.restore().is_err());
    assert_eq!(f.record(), pending);
    f.live.borrow_mut().v4.dns.clear();
    f.live.borrow_mut().v4.manual_dns = false;
    f.restore().unwrap();
    assert_eq!(*f.live.borrow(), pending.before);
    assert!(!f.record().pending);
}

#[test]
fn removing_hardware_during_undo_does_not_lose_the_recovery_destination() {
    let f = Fixture::new();
    f.change(Change::Static(&manual())).unwrap();
    let static_state = f.live.borrow().clone();
    f.outcome.set(Outcome::Removed);
    assert!(f.change(Change::Restore(RestoreMode::Previous)).is_err());
    // The write never reached the hardware, but read-back was unavailable.
    f.live.replace(static_state);
    assert!(f.record().pending);
    f.restore().unwrap();
    assert_eq!(f.live.borrow().v4, V4::automatic());
}

#[test]
fn undoing_ipv6_reenable_keeps_the_original_manual_parameters() {
    let f = Fixture::new();
    let initial = f.live.borrow().v6.clone();
    f.change(Change::Toggle(true)).unwrap();
    f.change(Change::Toggle(false)).unwrap();
    f.restore().unwrap();
    assert_eq!(f.live.borrow().v6.mode, V6Mode::Disabled);
    f.change(Change::Toggle(false)).unwrap();
    assert_eq!(f.live.borrow().v6, initial);
}

#[test]
fn never_overwrite_ipv6_settings_edited_outside_the_client() {
    let f = Fixture::new();
    f.change(Change::Toggle(true)).unwrap();
    f.live.borrow_mut().v6.manual_dns = true;
    assert!(f.change(Change::Toggle(false)).is_err());
    assert_eq!(f.writes.get(), 1);
}

#[test]
fn journal_unlocks_even_if_a_duplicate_handle_is_still_open() {
    let f = Fixture::new();
    fs::create_dir_all(&f.dir).unwrap();
    let guard = JournalLock::acquire(&f.dir).unwrap();
    let duplicate = guard.0.try_clone().unwrap();
    assert!(JournalLock::acquire(&f.dir).is_err());
    drop(guard);
    let _next = JournalLock::acquire(&f.dir).unwrap();
    drop(duplicate);
}

#[test]
fn lock_held_by_another_writer_refuses_operation() {
    let f = Fixture::new();
    f.change(Change::Static(&manual())).unwrap();
    let file = fs::File::open(f.dir.join(".lock")).unwrap();
    file.try_lock().unwrap();
    assert!(f.change(Change::Toggle(true)).is_err());
    assert_eq!(f.writes.get(), 1);
}

#[test]
fn missing_pinned_card_must_not_fall_back_to_an_unrelated_profile() {
    let f = Fixture::new();
    f.change(Change::Static(&manual())).unwrap();
    for mode in [
        RestoreMode::Previous,
        RestoreMode::Automatic,
        RestoreMode::Ipv6,
    ] {
        assert!(recoverable_target(&f.dir, Some("en5"), mode).is_err());
        assert_eq!(
            recoverable_target(&f.dir, Some("en0"), mode),
            Ok(f.target.clone())
        );
    }
    assert!(recoverable_target(&f.dir, None, RestoreMode::Automatic).is_err());
}

#[test]
fn reports_actual_ipv6_state_after_undo() {
    let f = Fixture::new();
    assert!(transaction(&f, &f.dir, f.target.clone(), Change::Toggle(true)).unwrap());
    assert!(
        !transaction(
            &f,
            &f.dir,
            f.target.clone(),
            Change::Restore(RestoreMode::Previous)
        )
        .unwrap()
    );
}

#[cfg(unix)]
#[test]
fn unix_backup_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    f.change(Change::Static(&manual())).unwrap();
    for item in [f.dir.clone(), f.target.file(&f.dir)] {
        assert_eq!(fs::metadata(item).unwrap().permissions().mode() & 0o077, 0);
    }
}

#[cfg(windows)]
#[test]
fn windows_backup_cannot_be_read_as_plaintext_json() {
    let f = Fixture::new();
    f.change(Change::Static(&manual())).unwrap();
    let bytes = fs::read(f.target.file(&f.dir)).unwrap();
    assert!(serde_json::from_slice::<Backup>(&bytes).is_err());
    assert_eq!(f.record().target, f.target);
}

#[test]
fn same_device_different_uuid_or_edited_profile_invalidates_preview() {
    let f = Fixture::new();
    let preview = capture(&f, &f.dir, f.target.clone()).unwrap();
    let mut other = f.target.clone();
    other.profile = "profile-B".into();
    assert!(
        checked_transaction(&f, &f.dir, other, Change::Static(&manual()), Some(&preview)).is_err()
    );
    f.live.borrow_mut().v4 = preview.before.v4.edit(&manual());
    assert!(
        checked_transaction(
            &f,
            &f.dir,
            f.target.clone(),
            Change::Restore(RestoreMode::Automatic),
            Some(&preview)
        )
        .is_err()
    );
    assert_eq!(f.writes.get(), 0);
    assert!(!f.target.file(&f.dir).exists());
}

#[test]
fn unplugged_ethernet_does_not_redirect_ipv6_or_restore_to_wifi() {
    let f = Fixture::new();
    let preview = capture(&f, &f.dir, f.target.clone()).unwrap();
    let mut wifi = f.target.clone();
    wifi.device = "wlan0".into();
    wifi.mac += 1;
    for op in [
        Change::Toggle(true),
        Change::Restore(RestoreMode::Automatic),
        Change::Restore(RestoreMode::Ipv6),
        Change::Restore(RestoreMode::Previous),
    ] {
        assert!(checked_transaction(&f, &f.dir, wifi.clone(), op, Some(&preview)).is_err());
    }
    assert_eq!(f.writes.get(), 0);
    assert!(
        checked_transaction(
            &f,
            &f.dir,
            f.target.clone(),
            Change::Toggle(true),
            Some(&preview)
        )
        .unwrap()
    );
    assert_eq!(f.writes.get(), 1);
}
