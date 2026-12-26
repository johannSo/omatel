# omatel's architecture

omatel is the shared core: the crates below and `omatel-agent`. Phone
(`omaphone`) and Messages (`omamessages`) are in their own repositories and
use the crates as git dependencies pinned to an omatel release tag.

## The pieces

```
  Phone (omaphone)        Messages (omamessages)       the shell (lock-screen call card, T5)
        │   read calls.db, contacts      │  read/write messages.db (flags, drafts)
        └──────────────┬─────────────────┘
                       │ session bus: org.omamobile.Phone1, org.omamobile.Messages1
                omatel-agent ── org.freedesktop.Notifications (inline reply)
                       │      ── feedbackd (ring), callaudiod (route, mute)
                       │ system bus: org.freedesktop.ModemManager1
        omamobile-mmd (Omamobile)  or  ModemManager (elsewhere)
                       │
                omamobile-sitd ── the modem
```

- **One agent for both apps.** This was the owner's answer to Q12 of the
  telephony plan. `omatel-agent` is the only omatel process resident from
  login, and the only one that talks to ModemManager. The apps are
  ordinary GTK applications and start only when opened. The agent's API
  is the contract with the apps and with the shell; `omatel-api`
  documents it:
  - **`org.omamobile.Phone1`:** Dial, Answer, Decline, Hangup, SendDtmf,
    SetMute, SetRoute, ListCalls, MarkMissedSeen; the IncomingCall,
    CallStateChanged and CallLogChanged signals; and the ModemState,
    EmergencyNumbers, Muted, Route, AudioRouting and MissedCalls
    properties.
  - **`org.omamobile.Messages1`:** Send, SendToConversation, Retry,
    MarkRead, OpenConversation; the MessagesChanged signal; and the Ready
    and ModemState properties.
- **Starting.** A systemd user unit starts the agent at login. D-Bus
  activation starts it too, whenever an app or the shell calls one of its
  names first.
- **Storage.** The agent writes the stores; the apps read them directly
  and write only their own changes: read flags, pins, archives, drafts and
  deletions. Each store is a SQLite database in WAL mode, so readers and
  writers in different processes don't block each other, and commits are
  `synchronous=FULL`.
- **Contacts** are a vdir: a vCard folder with one `.vcf` file per
  contact, in `~/.local/share/contacts/<book>/`. Every app reads it. A
  vdir sync tool (vdirsyncer, pimsync) can keep it in step with a CardDAV
  server; omatel itself has no sync code (§6 of the plan, option A).
  Edits keep every vCard line they don't change, so a synced card loses
  nothing.
  - The book remembers each file's modification time, size and inode, and
    reloads only the files that were added, changed (in place or
    replaced) or removed. The apps watch `AddressBook::watch_dirs()` (the
    root and every book) and refresh that list after each change, so a
    book created later is watched too.
  - A save checks the file's stamp first: when the card changed on disk
    since it was read, it returns `Error::Conflict` and writes nothing.
  - Photos stay in the files. A contact carries `has_photo`, and
    `AddressBook::photo()` reads the picture when it is shown; saving puts
    the file's PHOTO back.
  - Import merges: a card joins the contact with its UID, or else the one
    with the same name (case and spacing ignored) and a shared number (an
    email, for cards without numbers). Numbers, emails, categories and
    other lines are united. Google's and Apple's labels (`item1.TEL` with
    `item1.X-ABLabel`) become `Phone::label` and `Email::label` and are
    written back as groups.

## Crates

| Crate | What |
| --- | --- |
| `omatel-mm` | zbus 5 proxies for ModemManager 1.24 (Modem, Modem3gpp, Voice, Call, Messaging, Sms, Sim, Signal), MM's enum values, `SmsInfo`, timestamps |
| `omatel-store` | `MessageStore` (conversations, participants, messages with a `transport` column, MMS parts, FTS5), `CallLog`, `BlockList`, migrations through `user_version`, JSON export |
| `omatel-contacts` | the vdir address book; vCard 2.1/3.0/4.0 in, 3.0 out; E.164 through the `phonenumber` crate (Apache-2.0); loose matching on the last 7 digits; T9; the fixed emergency list |
| `omatel-notify` | `org.freedesktop.Notifications` with actions, inline reply (`NotificationReplied`) and lock-screen hints |
| `omatel-theme` | the Omarchy palette from `colors.toml` (from gliff, by way of omacam), and the shared stylesheet |
| `omatel-api` | the agent's session-bus API (proxies, `CallInfo`) and the shared settings |
| `omatel-mock` | test doubles, never shipped: a private dbus-daemon, a scripted ModemManager, a recording notification server, fictional demo data |

## Calls

An incoming call:

1. ModemManager's `Voice.CallAdded` arrives. The agent follows the call
   object's `StateChanged` signals from then on.
2. If the number is blocked, the agent hangs up at once and logs the call
   as blocked. Nothing is shown and nothing rings.
3. Otherwise the agent sends IncomingCall and CallStateChanged, shows a
   critical notification with Answer and Decline, and asks feedbackd for
   `phone-incoming-call`. It also starts `omaphone --incoming ID`, which
   hands the call to a Phone that is already running.
4. A call that turns active stops the ringing and withdraws the
   notification. The agent then switches callaudiod to call mode, if
   callaudiod runs, and sends any post-dial touch tones.
5. When the call ends, the agent writes the call log entry (answered,
   missed, declined, blocked, unanswered or failed). A missed call raises
   a missed-call notification. The call object is then deleted from
   ModemManager.

**Emergency numbers are refused** by the agent's `Dial`: the fixed list
(112, 911, 000, 08, 110, 118, 119, 999) and the SIM's list. They never
reach the modem. Phone checks first and shows a full-screen message
instead. This stays until the telephony plan's emergency tests (§3.3)
pass on a carrier.

**Call audio** belongs to phase T4. SetMute and SetRoute go to callaudiod
when it runs (`AudioRouting` is then true). Until then the agent records
the choice and reports it, and the in-call screen says that routing
arrives with call audio support.

## Messages

**Receiving.** A `Messaging.Added` message is read with one GetAll. What
happens next depends on what it is:
- **A received text:** committed to `messages.db` first, then deleted
  from the modem with `Messaging.Delete`. If the agent crashes in
  between, the message is stored again on the next pass; its dedupe key
  (number, network timestamp, a text hash) turns the second copy into a
  no-op, so a crash duplicates nothing and loses nothing.
- **Binary data with no text** (a WAP push, which is an MMS
  notification): left on the modem for mmsd-tng.
- **Our own outgoing messages** (SUBMIT PDUs): ignored.

**Notifications.** There is one per conversation, replaced as messages
arrive. It offers an inline reply where the server supports one,
otherwise a Reply button that opens Messages.
- A muted conversation, a blocked sender, or notifications turned off
  means no notification. The message is still stored.
- While the phone is locked (logind's LockedHint, or an active
  `org.freedesktop.ScreenSaver`), the notification says only "New
  message", unless the owner turned on details. Every notification also
  carries `x-omamobile-public-summary`, so a lock screen that reads it
  stays private even when the lock state can't be read.
- Every notification speaks for an app, not for the agent: message
  notifications come from "Messages" (`org.omamobile.Messages`, its
  icon), call notifications from "Phone" (`org.omamobile.Phone`). The
  name is the freedesktop `app_name`, the title Omarchy's notification
  shade and the lock screen show on the card.

**Sending.** The message is written as `sending`, then sent in the
background: `Messaging.Create`, then `Sms.Send`. Text to one person goes
as SMS; anything with an attachment, and anything to a group, as MMS
(below).
- Delivery reports are requested by default, and the message object
  stays on the modem while the report is awaited, for 48 hours at most.
- A failure marks the message `failed`. Retry sends it again in its
  place in the thread.
- A send interrupted by the agent stopping is marked failed at the next
  start.

## MMS

mmsd-tng (`org.ofono.mms` on the session bus, a user service) does the
network side: it takes the WAP push from ModemManager, fetches the message
from the MMSC over the mobile data bearer, and posts what is sent. The
agent follows it as it comes and goes (`MmsReady` on Messages1) and is its
client (`apps/omatel-agent/src/mms.rs`):
- **Receiving.** When mmsd-tng appears, `GetMessages` is read once; after
  that `MessageAdded`. A received message is stored like an SMS: the text
  from its text/plain parts, every other part copied out of mmsd-tng's PDU
  file (each attachment is an offset and a length in it) into a folder of
  its own, `parts/<uuid>/`, in the data directory. The UUID is random, so a
  folder's name never comes back. The files take their extension from the
  part's type (`.bin` for one we don't know), never from the name the
  sender chose. Then the message is deleted from mmsd-tng.
  The store keys MMS by mmsd-tng's object path (unique), so a crash in
  between, or a message reported twice, stores nothing twice.
- **Groups.** A conversation is everyone on the message, the sender and
  the recipients, except the phone's own numbers (mmsd-tng's `Modem
  Number`, ModemManager's `OwnNumbers`). Its address is the members'
  numbers sorted and comma-joined; each message records its sender.
- **Sending.** `SendWithAttachments` and `SendToConversationWithAttachments`
  copy the attachment files into a `parts/<uuid>/` before they return,
  then hand text and files to `SendMessage` (mmsd-tng builds the SMIL; it
  has 30 seconds to answer, so one that hangs holds up nothing else). The
  message follows mmsd-tng's status: `sent`, `sending_failed`,
  `delivered`. It stays in mmsd-tng while a delivery report is awaited
  (48 hours at most) and is deleted there after. The carrier's limits
  (`TotalMaxAttachmentSize`, `MaxAttachments`) are checked first, on the
  file sizes alone: too much is refused with the reason before anything is
  read, copied or stored. While mmsd-tng isn't there to ask, 10 MB is the
  most that is copied in, and the limits are checked when it is sent.
- **Metadata.** Pictures and videos go without it, so a photo doesn't say
  where it was taken (`apps/omatel-agent/src/metadata.rs`). The image data
  isn't encoded again, and how the picture is turned is kept. JPEG, PNG,
  WebP, GIF, MP4, MOV and 3GP are cleaned, the times a video was made
  included. Every other picture or video is refused (HEIF, AVIF, JPEG XL,
  TIFF, camera raw files, BMP, WebM, Matroska, AVI), and so are files too
  damaged to read. The owner's own file is never changed.
- **mmsd-tng not running.** The message is kept as failed with the reason
  ("The MMS service (mmsd-tng) isn't running"); Retry sends it once
  mmsd-tng runs. The With Attachments calls also answer
  `org.omamobile.Messages1.Error.MmsUnavailable`.
- **Deleting.** The apps delete straight in the store. Triggers list the
  deleted messages' mmsd-tng paths and attachment files
  (`mms_forgotten`, `files_forgotten`), and the agent deletes those from
  mmsd-tng and from disk when it attaches and every ten minutes. A
  forgotten path is never imported again. When the agent starts it also
  deletes the files under `parts/` that no message names, left by a crash
  or by messages deleted under 0.2.
- **A message that can't be stored** (a full disk) stays in mmsd-tng, or on
  the modem for an SMS, and a notification tells the owner, without saying
  who wrote.
- Read state isn't mirrored to mmsd-tng: a received message no longer
  exists there once it is stored.

## Privacy

- Logs carry states, counts and object paths only: never a number, a
  name or message text. The chain test checks the agent's log.
- The databases and the export files are mode 0600, in a mode-0700
  directory.
- IMEI and IMSI are never read (Q9).

## Not yet

- **MMS on a phone (T3):** the client side above is tested against a
  scripted mmsd-tng only. The data bearer, the carrier's MMSC settings and
  mmsd-tng's user unit are the phone's part.
- **Call audio (T4):** callaudiod, earpiece and speaker routing, and
  Bluetooth.
- **The lock-screen call card and inline reply in Omarchy's
  notifications (T5).**
- **Hold, swap, conference and USSD (T8).**
- **CardDAV sync:** an external vdir sync tool.
