// SPDX-License-Identifier: GPL-3.0-or-later
//! The agent as mmsd-tng's client, end to end: the scripted mmsd-tng
//! (`omatel_mock::mmsd`) and the notification server on a private
//! "session" bus, the scripted ModemManager on a private "system" bus,
//! and the agent driven through `org.omamobile.Messages1`. Every number is
//! a fictional 555-01xx one.

use std::time::Duration;

use futures_util::StreamExt;
use omatel_agent::{Config, Launcher, LockProbe};
use omatel_api::Messages1Proxy;
use omatel_contacts::{AddressBook, Contact, Phone, PhoneKind};
use omatel_mock::bus::PrivateBus;
use omatel_mock::mm::MockModem;
use omatel_mock::mmsd::{Incoming, MockMmsd};
use omatel_mock::notifications::MockNotifications;
use omatel_store::{MessageState, MessageStore};

const FRIEND: &str = "+12025550100";
const OTHER: &str = "+12025550102";
const STRANGER: &str = "+12025550150";
const ME: &str = "+12025550199";

/// The smallest pictures with nothing to take out: they are sent as they are.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\
    \0\0\0\x0dIHDR\0\0\0\x01\0\0\0\x01\x08\0\0\0\0\x3a\x7e\x9b\x55\
    \0\0\0\0IEND\xae\x42\x60\x82";
const JPEG: &[u8] = b"\xff\xd8\xff\xda\0\x02data\xff\xd9";

struct Rig {
    _system: PrivateBus,
    session: PrivateBus,
    dir: tempfile::TempDir,
    modem: MockModem,
    notes: MockNotifications,
    messages: Messages1Proxy<'static>,
}

impl Rig {
    fn store(&self) -> MessageStore {
        MessageStore::open(&self.dir.path().join("data/messages.db")).unwrap()
    }

    /// Every file under `parts/`, relative to the data directory.
    fn part_files(&self) -> Vec<String> {
        part_files(&self.dir.path().join("data"))
    }

    fn write_settings(&self, text: &str) {
        std::fs::create_dir_all(self.dir.path().join("config")).unwrap();
        std::fs::write(self.dir.path().join("config/settings.toml"), text).unwrap();
    }

    /// A mock mmsd-tng on the session bus, its name not taken yet.
    async fn mmsd(&self) -> MockMmsd {
        let m = MockMmsd::serve(self.session.connect().await.unwrap())
            .await
            .unwrap();
        m.set_own_number(ME);
        m
    }

    async fn mmsd_running(&self) -> MockMmsd {
        let m = self.mmsd().await;
        m.claim().await.unwrap();
        eventually(|| async { self.messages.mms_ready().await.unwrap_or(false) }).await;
        m
    }

    /// A file to attach, in the test's directory.
    fn file(&self, name: &str, bytes: &[u8]) -> String {
        let p = self.dir.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        p.to_string_lossy().into_owned()
    }
}

fn part_files(data: &std::path::Path) -> Vec<String> {
    let mut files = Vec::new();
    for folder in std::fs::read_dir(data.join("parts")).into_iter().flatten() {
        for f in std::fs::read_dir(folder.unwrap().path()).unwrap() {
            let p = f.unwrap().path();
            files.push(p.strip_prefix(data).unwrap().to_string_lossy().into_owned());
        }
    }
    files.sort();
    files
}

/// mmsd-tng installed (its user unit in place) but not started: the
/// phones this is for.
async fn rig() -> Rig {
    rig_with(true).await
}

async fn rig_with(installed: bool) -> Rig {
    rig_in(tempfile::tempdir().unwrap(), installed).await
}

/// The agent started on what `dir` holds already.
async fn rig_in(dir: tempfile::TempDir, installed: bool) -> Rig {
    let system = PrivateBus::start().unwrap();
    let session = PrivateBus::start().unwrap();
    let mut book = AddressBook::open(dir.path().join("contacts"), "US");
    let mut c = Contact::new("Alex Example");
    c.phones.push(Phone {
        number: "(202) 555-0100".into(),
        kind: PhoneKind::Mobile,
        label: String::new(),
    });
    book.save(&c).unwrap();
    let modem = MockModem::start(system.connect().await.unwrap())
        .await
        .unwrap();
    let notes = MockNotifications::start(session.connect().await.unwrap(), true)
        .await
        .unwrap();
    let cfg = Config {
        data_dir: dir.path().join("data"),
        contacts_dir: dir.path().join("contacts"),
        settings_path: dir.path().join("config/settings.toml"),
        launcher: Launcher::Off,
        lock_probe: LockProbe::Fixed(false),
        dnd_path: dir.path().join("omarchy/notifications.json"),
        mms_units: vec![dir.path().join("systemd/user/mmsd-tng.service")],
        mms_timeout: Duration::from_secs(2),
    };
    if installed {
        std::fs::create_dir_all(dir.path().join("systemd/user")).unwrap();
        std::fs::write(dir.path().join("systemd/user/mmsd-tng.service"), "").unwrap();
    }
    let sys = system.connect().await.unwrap();
    let ses = session.connect().await.unwrap();
    tokio::spawn(async move {
        omatel_agent::run(cfg, sys, ses).await.unwrap();
    });
    let client = session.connect().await.unwrap();
    let dbus = zbus::fdo::DBusProxy::new(&client).await.unwrap();
    for _ in 0..200 {
        if dbus
            .name_has_owner("org.omamobile.Messages1".try_into().unwrap())
            .await
            .unwrap()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let messages = Messages1Proxy::builder(&client)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .unwrap();
    let rig = Rig {
        _system: system,
        session,
        dir,
        modem,
        notes,
        messages,
    };
    eventually(|| async { rig.messages.ready().await.unwrap_or(false) }).await;
    rig
}

async fn eventually<F, Fut>(f: F)
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..250 {
        if f().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("condition not reached in 5 s");
}

async fn next<S: futures_util::Stream + Unpin>(s: &mut S) -> S::Item {
    tokio::time::timeout(Duration::from_secs(5), s.next())
        .await
        .expect("timed out")
        .expect("stream ended")
}

fn text(t: &str) -> (String, String, Vec<u8>) {
    (
        "text_0001.txt".into(),
        "text/plain;charset=utf-8".into(),
        t.as_bytes().to_vec(),
    )
}

fn image(id: &str, bytes: &[u8]) -> (String, String, Vec<u8>) {
    (id.into(), "image/jpeg".into(), bytes.to_vec())
}

#[tokio::test]
async fn incoming_group_mms_is_stored_with_its_picture_and_notified() {
    let r = rig().await;
    let mmsd = r.mmsd_running().await;
    let mut changed = r.messages.receive_messages_changed().await.unwrap();
    let path = mmsd
        .receive(&Incoming {
            sender: FRIEND.into(),
            recipients: vec![ME.into(), OTHER.into()],
            date: "2026-10-14T09:30:00+0000".into(),
            parts: vec![
                (
                    "smil".into(),
                    "application/smil".into(),
                    b"<smil/>".to_vec(),
                ),
                text("See you there"),
                image("<photo.jpg>", b"JPEGDATA"),
            ],
        })
        .await
        .unwrap();
    let conv = next(&mut changed).await.args().unwrap().conversation;
    // Stored, then deleted from mmsd-tng.
    eventually(|| async { mmsd.deleted().contains(&path.to_string()) }).await;
    let store = r.store();
    let c = store.conversation(conv).unwrap().unwrap();
    assert_eq!(c.address, format!("{FRIEND},{OTHER}"));
    let msgs = store.messages(conv, 10, None).unwrap();
    assert_eq!(msgs.len(), 1);
    let m = &msgs[0];
    assert_eq!(m.transport, "mms");
    assert_eq!(m.body, "See you there");
    assert_eq!(m.sender, FRIEND);
    assert_eq!(m.sent_at, Some(1_791_970_200_000));

    let parts = r.messages.list_parts(m.id).await.unwrap();
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].mime, "image/jpeg");
    assert_eq!(parts[0].size, 8);
    assert_eq!(parts[0].name(), "photo.jpg");
    assert_eq!(std::fs::read(&parts[0].path).unwrap(), b"JPEGDATA");

    eventually(|| async {
        r.notes
            .open()
            .iter()
            .any(|n| n.body == "Alex: See you there")
    })
    .await;
    let n = r
        .notes
        .open()
        .into_iter()
        .find(|n| n.body == "Alex: See you there")
        .unwrap();
    assert_eq!(n.summary, "Alex Example, (202) 555-0102");
}

#[tokio::test]
async fn a_picture_alone_says_picture_and_comes_to_a_one_to_one_thread() {
    let r = rig().await;
    let mmsd = r.mmsd_running().await;
    // No own number known: the single recipient is this phone.
    mmsd.set_own_number("");
    let mut changed = r.messages.receive_messages_changed().await.unwrap();
    mmsd.receive(&Incoming {
        sender: STRANGER.into(),
        recipients: vec![ME.into()],
        date: "2026-10-14T09:30:00+0000".into(),
        parts: vec![image("", b"PIXELS")],
    })
    .await
    .unwrap();
    let conv = next(&mut changed).await.args().unwrap().conversation;
    let c = r.store().conversation(conv).unwrap().unwrap();
    assert_eq!(c.address, STRANGER);
    let m = &r.store().messages(conv, 10, None).unwrap()[0];
    assert_eq!(m.body, "");
    assert_eq!(m.sender, "");
    let parts = r.messages.list_parts(m.id).await.unwrap();
    assert_eq!(parts[0].name(), "part.jpg");
    eventually(|| async {
        r.notes
            .open()
            .iter()
            .any(|n| n.summary == "(202) 555-0150" && n.body == "Picture")
    })
    .await;
}

#[tokio::test]
async fn mms_waiting_in_mmsd_is_imported_when_it_starts_and_cleaned_up() {
    let r = rig().await;
    assert!(!r.messages.mms_ready().await.unwrap());
    // mmsd-tng holds a message before the agent can see it.
    let mmsd = r.mmsd().await;
    let path = mmsd
        .receive(&Incoming {
            sender: FRIEND.into(),
            recipients: vec![ME.into()],
            date: "2026-10-14T09:30:00+0000".into(),
            parts: vec![text("waiting for you")],
        })
        .await
        .unwrap();
    mmsd.claim().await.unwrap();
    eventually(|| async { mmsd.deleted().contains(&path.to_string()) }).await;
    assert!(r.messages.mms_ready().await.unwrap());
    let store = r.store();
    let hits = store.search("waiting", 5).unwrap();
    assert_eq!(hits.len(), 1);
    // Imported from the list: its time is the network's.
    assert_eq!(hits[0].message.at, 1_791_970_200_000);

    // Deleted in Messages (straight in the store): forgotten, and the
    // agent drops the note once mmsd-tng no longer has the message.
    store.delete_conversation(hits[0].conversation_id).unwrap();
    assert_eq!(store.forgotten_mms().unwrap(), vec![path.to_string()]);
    mmsd.stop().await.unwrap();
    eventually(|| async { !r.messages.mms_ready().await.unwrap_or(true) }).await;
    mmsd.claim().await.unwrap();
    eventually(|| async { r.store().forgotten_mms().unwrap().is_empty() }).await;
}

#[tokio::test]
async fn group_send_goes_as_mms_and_follows_mmsd() {
    let r = rig().await;
    let mmsd = r.mmsd_running().await;
    let pic = r.file("cat.png", PNG);
    let (conv, id) = r
        .messages
        .send_with_attachments(&[OTHER, FRIEND], "Hello all", &[(&pic, "image/png")])
        .await
        .unwrap();
    // The caller's file may go: the agent has its own copy.
    std::fs::remove_file(&pic).unwrap();
    eventually(|| async { mmsd.sent().len() == 1 }).await;
    let sent = &mmsd.sent()[0];
    assert_eq!(sent.recipients, vec![FRIEND, OTHER]);
    assert_eq!(sent.delivery_report, Some(true));
    assert_eq!(
        sent.attachments,
        vec![
            (
                "text.txt".into(),
                "text/plain".into(),
                b"Hello all".to_vec()
            ),
            ("cat.png".into(), "image/png".into(), PNG.to_vec()),
        ]
    );
    let c = r.store().conversation(conv).unwrap().unwrap();
    assert_eq!(c.numbers, vec![FRIEND, OTHER]);
    let m = r.store().message(id).unwrap().unwrap();
    assert_eq!(m.transport, "mms");
    assert_eq!(m.body, "Hello all");
    let parts = r.messages.list_parts(id).await.unwrap();
    assert_eq!(std::fs::read(&parts[0].path).unwrap(), PNG);

    // mmsd-tng's "sent", then the delivery report.
    eventually(|| async { r.store().message(id).unwrap().unwrap().state == MessageState::Sent })
        .await;
    assert!(mmsd.held().contains(&sent.path), "kept for its report");
    mmsd.set_status(&sent.path, "delivered").await.unwrap();
    eventually(|| async {
        r.store().message(id).unwrap().unwrap().state == MessageState::Delivered
    })
    .await;
    eventually(|| async { mmsd.deleted().contains(&sent.path) }).await;

    // A plain text to the group is an MMS too (SMS has no groups).
    let id2 = r
        .messages
        .send_to_conversation(conv, "One more thing")
        .await
        .unwrap();
    eventually(|| async { mmsd.sent().len() == 2 }).await;
    assert_eq!(
        mmsd.sent()[1].attachments,
        vec![(
            "text.txt".into(),
            "text/plain".into(),
            b"One more thing".to_vec()
        )]
    );
    assert_eq!(r.store().message(id2).unwrap().unwrap().transport, "mms");
    assert!(r.modem.sent().is_empty());
    // The text files handed to mmsd-tng are not kept: they go once
    // SendMessage has returned. The picture stays.
    let store = r.store();
    let kept: Vec<String> = store.part_files().unwrap().into_iter().collect();
    assert_eq!(kept.len(), 1);
    eventually(|| async { r.part_files() == kept }).await;
}

/// SQLite gives a deleted newest message's id to the next one: the sweep
/// of the first message's files must not touch the second's.
#[tokio::test]
async fn a_picture_sent_again_after_deleting_it_keeps_its_file() {
    let r = rig().await;
    let _mmsd = r.mmsd_running().await;
    let pic = r.file("cat.png", PNG);
    let mut ids = Vec::new();
    let mut files = Vec::new();
    for _ in 0..2 {
        let (_, id) = r
            .messages
            .send_with_attachments(&[FRIEND], "", &[(&pic, "image/png")])
            .await
            .unwrap();
        eventually(|| async {
            r.store().message(id).unwrap().unwrap().state == MessageState::Sent
        })
        .await;
        ids.push(id);
        files.push(r.store().parts(id).unwrap()[0].file.clone());
        if ids.len() == 1 {
            r.store().delete_message(id).unwrap();
        }
    }
    assert_eq!(ids[0], ids[1], "the case this is about");
    assert_ne!(files[0], files[1]);
    // The next sweep takes what is on this list.
    assert_eq!(r.store().forgotten_files().unwrap(), vec![files[0].clone()]);
    assert!(r.dir.path().join("data").join(&files[1]).exists());
}

/// Files no message names go when the agent starts: a crash between
/// copying and storing, and an MMS deleted under omatel 0.2 after
/// `--downgrade-store 1`, which keeps no list of files.
#[tokio::test]
async fn files_no_message_names_go_at_start() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let db = data.join("messages.db");
    let write = |rel: &str| {
        let p = data.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"x").unwrap();
    };
    {
        let store = MessageStore::open(&db).unwrap();
        let c = store.conversation_for(FRIEND, &[FRIEND]).unwrap();
        let part = |file: &str| omatel_store::NewPart {
            mime: "image/png".into(),
            file: file.into(),
            size: 1,
        };
        store
            .insert_outgoing_mms(c, "kept", &[part("parts/kept/a.png")])
            .unwrap();
        store
            .insert_outgoing_mms(c, "deleted", &[part("parts/deleted/a.png")])
            .unwrap();
    }
    for f in [
        "parts/kept/a.png",
        "parts/kept/b.png",
        "parts/deleted/a.png",
    ] {
        write(f);
    }
    write("parts/crashed/a.png");
    MessageStore::downgrade(&db, 1).unwrap();
    {
        // As omatel 0.2 deletes a message.
        let old = rusqlite::Connection::open(&db).unwrap();
        old.pragma_update(None, "foreign_keys", "ON").unwrap();
        let n = old
            .execute("DELETE FROM messages WHERE body = 'deleted'", [])
            .unwrap();
        assert_eq!(n, 1);
    }
    assert_eq!(part_files(&data).len(), 4);
    let r = rig_in(dir, true).await;
    eventually(|| async { r.part_files() == vec!["parts/kept/a.png"] }).await;
    assert!(!data.join("parts/deleted").exists());
}

/// An mmsd-tng that takes a message and never answers fails that message
/// and doesn't hold up the next.
#[tokio::test]
async fn an_mmsd_that_hangs_does_not_block_later_messages() {
    let r = rig().await;
    let mmsd = r.mmsd_running().await;
    mmsd.set_hang_sends(true);
    let (conv, id) = r
        .messages
        .send_with_attachments(&[FRIEND, OTHER], "hangs", &[])
        .await
        .unwrap();
    eventually(|| async { r.store().message(id).unwrap().unwrap().state == MessageState::Failed })
        .await;
    assert_eq!(
        r.store().message(id).unwrap().unwrap().error.as_deref(),
        Some("The MMS service didn't answer")
    );
    mmsd.set_hang_sends(false);
    let id = r.messages.send_to_conversation(conv, "goes").await.unwrap();
    eventually(|| async { r.store().message(id).unwrap().unwrap().state == MessageState::Sent })
        .await;
}

/// A message that can't be stored stays in mmsd-tng, leaves no file, and
/// the owner hears of it, without who wrote.
#[tokio::test]
async fn a_message_that_cannot_be_stored_is_announced() {
    let r = rig().await;
    let mmsd = r.mmsd_running().await;
    // Nothing can be written under parts/.
    std::fs::write(r.dir.path().join("data/parts"), b"").unwrap();
    let path = mmsd
        .receive(&Incoming {
            sender: FRIEND.into(),
            recipients: vec![ME.into()],
            date: "2026-10-14T09:30:00+0000".into(),
            parts: vec![text("hello"), image("<photo.jpg>", b"JPEGDATA")],
        })
        .await
        .unwrap();
    eventually(|| async {
        r.notes
            .open()
            .iter()
            .any(|n| n.summary == "A message couldn't be saved" && !n.body.contains("Alex"))
    })
    .await;
    assert!(mmsd.held().contains(&path.to_string()));
    assert!(r.store().search("hello", 5).unwrap().is_empty());
}

#[tokio::test]
async fn text_to_one_person_stays_sms() {
    let r = rig().await;
    let mmsd = r.mmsd_running().await;
    let (_, id) = r
        .messages
        .send_with_attachments(&[FRIEND], "just text", &[])
        .await
        .unwrap();
    eventually(|| async { r.modem.sent().len() == 1 }).await;
    assert_eq!(r.modem.sent()[0].text, "just text");
    assert_eq!(r.store().message(id).unwrap().unwrap().transport, "sms");
    assert!(mmsd.sent().is_empty());
    assert!(r
        .messages
        .send_with_attachments(&[], "nobody", &[])
        .await
        .is_err());
    assert!(r
        .messages
        .send_with_attachments(&[FRIEND], "", &[("/nonexistent/x.png", "image/png")])
        .await
        .is_err());
}

#[tokio::test]
async fn without_mmsd_an_mms_fails_clearly_and_retry_sends_it() {
    let r = rig().await;
    r.write_settings("delivery_reports = false\n");
    let pic = r.file("a.jpg", JPEG);
    let mut changed = r.messages.receive_messages_changed().await.unwrap();
    let err = r
        .messages
        .send_with_attachments(&[FRIEND], "", &[(&pic, "image/jpeg")])
        .await
        .unwrap_err();
    assert!(err.to_string().contains("MmsUnavailable"), "{err}");
    let conv = next(&mut changed).await.args().unwrap().conversation;
    eventually(|| async {
        r.store()
            .messages(conv, 5, None)
            .unwrap()
            .first()
            .is_some_and(|m| m.state == MessageState::Failed)
    })
    .await;
    let m = r.store().messages(conv, 5, None).unwrap()[0].clone();
    assert_eq!(
        m.error.as_deref(),
        Some("The MMS service (mmsd-tng) isn't running")
    );

    let mmsd = r.mmsd_running().await;
    r.messages.retry(m.id).await.unwrap();
    eventually(|| async { mmsd.sent().len() == 1 }).await;
    eventually(|| async { r.store().message(m.id).unwrap().unwrap().state == MessageState::Sent })
        .await;
    // No report asked for: mmsd-tng's copy goes once sent.
    let path = mmsd.sent()[0].path.clone();
    eventually(|| async { mmsd.deleted().contains(&path) }).await;
}

/// A phone with no MMS service at all (mmsd-tng not installed): the agent
/// says so, refuses an attachment or a group message up front and stores
/// nothing; text to one person still goes as SMS. Once mmsd-tng turns up,
/// MMS is available.
#[tokio::test]
async fn without_an_mms_service_mms_is_refused_and_nothing_stored() {
    let r = rig_with(false).await;
    eventually(|| async { r.messages.ready().await.unwrap_or(false) }).await;
    assert!(!r.messages.mms_available().await.unwrap());
    assert!(!r.messages.mms_ready().await.unwrap());
    let pic = r.file("a.jpg", JPEG);
    let err = r
        .messages
        .send_with_attachments(&[FRIEND], "", &[(&pic, "image/jpeg")])
        .await
        .unwrap_err();
    assert!(err.to_string().contains("MmsUnavailable"), "{err}");
    let err = r
        .messages
        .send_with_attachments(&[FRIEND, OTHER], "hi all", &[])
        .await
        .unwrap_err();
    assert!(err.to_string().contains("MmsUnavailable"), "{err}");
    let store = r.store();
    assert!(store.conversations(false).unwrap().is_empty());
    // Nothing was copied in for a message that was never stored.
    assert!(!r.dir.path().join("data/parts").exists());

    let (conv, id) = r
        .messages
        .send_with_attachments(&[FRIEND], "plain text", &[])
        .await
        .unwrap();
    eventually(|| async { !r.modem.sent().is_empty() }).await;
    let m = r.store().message(id).unwrap().unwrap();
    assert_eq!((m.conversation_id, m.transport.as_str()), (conv, "sms"));

    // Messages follows the property, so its change is announced.
    let props = zbus::fdo::PropertiesProxy::builder(r.messages.inner().connection())
        .destination("org.omamobile.Messages1")
        .unwrap()
        .path("/org/omamobile/Messages1")
        .unwrap()
        .build()
        .await
        .unwrap();
    let mut changes = props.receive_properties_changed().await.unwrap();
    let _mmsd = r.mmsd_running().await;
    assert!(r.messages.mms_available().await.unwrap());
    loop {
        let c = next(&mut changes).await;
        let args = c.args().unwrap();
        if let Some(v) = args.changed_properties().get("MmsAvailable") {
            assert!(bool::try_from(v).unwrap());
            break;
        }
    }
}

#[tokio::test]
async fn a_refused_mms_is_failed_and_too_big_is_explained() {
    let r = rig().await;
    let mmsd = r.mmsd_running().await;
    mmsd.set_fail_sends(true);
    let (_, id) = r
        .messages
        .send_with_attachments(&[FRIEND, OTHER], "fails", &[])
        .await
        .unwrap();
    eventually(|| async { r.store().message(id).unwrap().unwrap().state == MessageState::Failed })
        .await;
    let path = mmsd.sent()[0].path.clone();
    eventually(|| async { mmsd.deleted().contains(&path) }).await;

    mmsd.set_fail_sends(false);
    mmsd.set_max_size(4);
    let pic = r.file("big.jpg", b"TOO MANY BYTES");
    let before = r.part_files();
    let err = r
        .messages
        .send_with_attachments(&[STRANGER], "", &[(&pic, "image/jpeg")])
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("AttachmentRefused"), "{err}");
    assert!(err.contains("Too big for MMS"), "{err}");
    // Refused before anything was copied or stored.
    assert_eq!(r.part_files(), before);
    assert_eq!(r.store().find_conversation(STRANGER).unwrap(), None);
    assert_eq!(mmsd.sent().len(), 1);
}

/// A picture goes out without its metadata, and one that can't be cleaned
/// doesn't go.
#[tokio::test]
async fn a_picture_is_sent_without_its_metadata() {
    let r = rig().await;
    let mmsd = r.mmsd_running().await;
    let gif = b"GIF89a\x01\0\x01\0\0\0\0\x21\xfe\x06secret\0\x3b";
    let clean = b"GIF89a\x01\0\x01\0\0\0\0\x3b";
    let pic = r.file("a.gif", gif);
    let (_, id) = r
        .messages
        .send_with_attachments(&[FRIEND], "", &[(&pic, "image/gif")])
        .await
        .unwrap();
    eventually(|| async { mmsd.sent().len() == 1 }).await;
    assert_eq!(mmsd.sent()[0].attachments[0].2, clean);
    assert_eq!(r.store().parts(id).unwrap()[0].size, clean.len() as i64);
    // The owner's own file is left alone.
    assert_eq!(std::fs::read(&pic).unwrap(), gif);

    for (name, bytes, mime) in [
        ("photo.dng", &b"II*\0raw"[..], "image/x-adobe-dng"),
        // Known by its type alone, however that is written.
        ("photo.bmp", b"BM", "Image/BMP; x=y"),
    ] {
        let file = r.file(name, bytes);
        let err = r
            .messages
            .send_with_attachments(&[FRIEND], "", &[(&file, mime)])
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("AttachmentRefused"), "{err}");
    }
    assert_eq!(mmsd.sent().len(), 1);
}
