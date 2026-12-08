//! Bonjour service discovery on Linux via Avahi over the system D-Bus (`org.freedesktop.Avahi`).
//! `Browser` owns its own `zbus::blocking::Connection::system()` so shutting it down on `Drop`
//! never disrupts shared session-bus features.

use crate::bonjour::{Event, Found, Lost, Outbox, SERVICES};
use crate::platform::pty::Notify;
use crate::platform::unix::mdns::{
    MAX_KNOWN, MAX_TXT, RESOLVE_TIMEOUT, UI_QUEUE, parse_txt_entry, split_service,
};
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use zbus::MatchRule;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type;
use zbus::names::BusName;
use zbus::zvariant::OwnedObjectPath;

const AVAHI_BUS: &str = "org.freedesktop.Avahi";
const AVAHI_SERVER2_IFACE: &str = "org.freedesktop.Avahi.Server2";
const AVAHI_BROWSER_IFACE: &str = "org.freedesktop.Avahi.ServiceBrowser";
const AVAHI_IF_UNSPEC: i32 = -1;
const AVAHI_PROTO_UNSPEC: i32 = -1;

type InstanceKey = (i32, i32, usize, String, String);

fn unavailable_err(err: impl std::fmt::Display) -> String {
    format!("Bonjour discovery is unavailable: avahi-daemon is not running ({err})")
}

/// Parses Avahi `aay` TXT records (`key=value` byte arrays) into `(key, value)` pairs, capped at
/// `MAX_TXT`.
pub(crate) fn parse_avahi_txt(records: &[Vec<u8>]) -> Vec<(String, String)> {
    let mut out = Vec::with_capacity(records.len().min(MAX_TXT));
    for entry in records {
        if out.len() >= MAX_TXT {
            break;
        }
        if let Some(pair) = parse_txt_entry(entry) {
            out.push(pair);
        }
    }
    out
}

pub struct Browser {
    events: Receiver<Event>,
    ui_tx: SyncSender<Event>,
    outbox: Arc<Mutex<Outbox>>,
    stop: Arc<AtomicBool>,
    conn: Option<Connection>,
    browser_paths: Vec<OwnedObjectPath>,
    worker: Option<JoinHandle<()>>,
}

impl Browser {
    pub fn start(notify: Notify) -> Result<Browser, String> {
        let conn = zbus::blocking::connection::Builder::system()
            .and_then(|b| b.method_timeout(RESOLVE_TIMEOUT).build())
            .map_err(unavailable_err)?;

        let dbus_proxy = zbus::blocking::fdo::DBusProxy::new(&conn).map_err(unavailable_err)?;
        let bus_name = BusName::try_from(AVAHI_BUS).map_err(unavailable_err)?;
        let initial_owner = dbus_proxy
            .get_name_owner(bus_name)
            .map_err(unavailable_err)?
            .to_string();

        // Confirm Avahi responds on Server2 before creating any ServiceBrowser objects.
        conn.call_method(
            Some(AVAHI_BUS),
            "/",
            Some(AVAHI_SERVER2_IFACE),
            "GetVersionString",
            &(),
        )
        .map_err(unavailable_err)?;

        // Register match rules and create MessageIterator before ServiceBrowserNew so early
        // ItemNew signals cannot race past subscription.
        let owner_rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender("org.freedesktop.DBus")
            .and_then(|b| b.interface("org.freedesktop.DBus"))
            .and_then(|b| b.member("NameOwnerChanged"))
            .and_then(|b| b.add_arg(AVAHI_BUS))
            .map(|b| b.build())
            .map_err(unavailable_err)?;
        dbus_proxy.add_match_rule(owner_rule).map_err(unavailable_err)?;

        for member in ["ItemNew", "ItemRemove"] {
            let rule = MatchRule::builder()
                .msg_type(Type::Signal)
                .sender(initial_owner.as_str())
                .and_then(|b| b.interface(AVAHI_BROWSER_IFACE))
                .and_then(|b| b.member(member))
                .map(|b| b.build())
                .map_err(unavailable_err)?;
            dbus_proxy.add_match_rule(rule).map_err(unavailable_err)?;
        }

        let messages = MessageIterator::from(conn.clone());
        let mut browser_paths = Vec::with_capacity(SERVICES.len());
        let mut browser_map = HashMap::with_capacity(SERVICES.len());

        for (service_idx, service) in SERVICES.iter().enumerate() {
            let (avahi_type, avahi_domain) = split_service(service);
            let reply = conn.call_method(
                Some(AVAHI_BUS),
                "/",
                Some(AVAHI_SERVER2_IFACE),
                "ServiceBrowserNew",
                &(AVAHI_IF_UNSPEC, AVAHI_PROTO_UNSPEC, avahi_type, avahi_domain, 0u32),
            );
            match reply.and_then(|r| r.body().deserialize::<OwnedObjectPath>()) {
                Ok(path) => {
                    browser_map.insert(path.as_str().to_string(), service_idx);
                    browser_paths.push(path);
                }
                Err(err) => {
                    free_browsers(&conn, &browser_paths);
                    let _ = conn.clone().close();
                    return Err(unavailable_err(err));
                }
            }
        }

        let (ui_tx, ui_rx) = mpsc::sync_channel::<Event>(UI_QUEUE);
        let outbox = Arc::new(Mutex::new(Outbox::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_conn = conn.clone();
        let worker_tx = ui_tx.clone();
        let worker_outbox = outbox.clone();
        let worker_stop = stop.clone();

        let worker = std::thread::Builder::new()
            .name("bonjour".into())
            .spawn(move || {
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    run(
                        worker_conn,
                        messages,
                        initial_owner,
                        browser_map,
                        worker_stop,
                        worker_tx,
                        worker_outbox,
                        notify,
                    )
                }));
            })
            .map_err(|e| {
                free_browsers(&conn, &browser_paths);
                let _ = conn.clone().close();
                format!("Bonjour thread: {e}")
            })?;

        Ok(Browser {
            events: ui_rx,
            ui_tx,
            outbox,
            stop,
            conn: Some(conn),
            browser_paths,
            worker: Some(worker),
        })
    }

    pub fn try_event(&self) -> Option<Event> {
        let ev = self.events.try_recv().ok();
        if let Ok(mut ob) = self.outbox.try_lock()
            && ob.waiting()
        {
            ob.flush(&mut |e| self.ui_tx.try_send(e).is_ok());
        }
        ev.or_else(|| self.events.try_recv().ok())
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(conn) = self.conn.take() {
            free_browsers(&conn, &self.browser_paths);
            self.browser_paths.clear();
            let _ = conn.close();
        }
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

fn free_browsers(conn: &Connection, paths: &[OwnedObjectPath]) {
    for path in paths {
        let _ = conn.call_method(
            Some(AVAHI_BUS),
            path.as_str(),
            Some(AVAHI_BROWSER_IFACE),
            "Free",
            &(),
        );
    }
}

fn avahi_owner_changed(msg: &zbus::Message) -> Option<String> {
    let header = msg.header();
    if header.sender().map(|s| s.as_str()) != Some("org.freedesktop.DBus")
        || header.member().map(|m| m.as_str()) != Some("NameOwnerChanged")
    {
        return None;
    }
    let (name, _old, new) = msg.body().deserialize::<(String, String, String)>().ok()?;
    (name == AVAHI_BUS).then_some(new)
}

#[allow(clippy::too_many_arguments)]
fn run(
    conn: Connection,
    messages: MessageIterator,
    initial_owner: String,
    browser_map: HashMap<String, usize>,
    stop: Arc<AtomicBool>,
    ui: SyncSender<Event>,
    outbox: Arc<Mutex<Outbox>>,
    notify: Notify,
) {
    let mut instances: HashMap<InstanceKey, Lost> = HashMap::new();
    let mut send = |e: Event| {
        let sent = ui.try_send(e).is_ok();
        if sent {
            notify();
        }
        sent
    };

    for msg in messages {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let Ok(msg) = msg else { break };

        if let Ok(mut ob) = outbox.lock() {
            ob.flush(&mut send);
        }

        if let Some(new_owner) = avahi_owner_changed(&msg) {
            if new_owner != initial_owner {
                break;
            }
            continue;
        }

        let header = msg.header();
        if header.message_type() != Type::Signal
            || header.sender().map(|s| s.as_str()) != Some(initial_owner.as_str())
            || header.interface().map(|i| i.as_str()) != Some(AVAHI_BROWSER_IFACE)
        {
            continue;
        }
        let Some(service_idx) = header.path().and_then(|p| browser_map.get(p.as_str())).copied() else {
            continue;
        };
        let Some(service) = crate::bonjour::service_type(SERVICES[service_idx]) else {
            continue;
        };

        match header.member().map(|m| m.as_str()) {
            Some("ItemNew") => {
                let Ok((interface, protocol, name, type_, domain, _flags)) =
                    msg.body().deserialize::<(i32, i32, String, String, String, u32)>()
                else {
                    continue;
                };
                if name.is_empty() {
                    continue;
                }
                let key = (
                    interface,
                    protocol,
                    service_idx,
                    name.to_ascii_lowercase(),
                    domain.to_ascii_lowercase(),
                );
                if instances.contains_key(&key) || instances.len() >= MAX_KNOWN {
                    continue;
                }
                let reply = conn.call_method(
                    Some(AVAHI_BUS),
                    "/",
                    Some(AVAHI_SERVER2_IFACE),
                    "ResolveService",
                    &(
                        interface,
                        protocol,
                        name.as_str(),
                        type_.as_str(),
                        domain.as_str(),
                        AVAHI_PROTO_UNSPEC,
                        0u32,
                    ),
                );
                if stop.load(Ordering::Acquire) {
                    break;
                }
                let Ok(reply) = reply else { continue };
                let Ok((_, _, resolved_name, _, _, _host, _aprotocol, address, port, txt_raw, _flags)) =
                    reply.body().deserialize::<(
                        i32,
                        i32,
                        String,
                        String,
                        String,
                        String,
                        i32,
                        String,
                        u16,
                        Vec<Vec<u8>>,
                        u32,
                    )>()
                else {
                    continue;
                };
                let final_name = if resolved_name.is_empty() { name } else { resolved_name };
                if address.is_empty() {
                    continue;
                }
                let txt = parse_avahi_txt(&txt_raw);
                let user = crate::bonjour::user_from_txt(&txt);
                let lost = Lost {
                    name: final_name.clone(),
                    service: service.clone(),
                    address: address.clone(),
                };
                let already_emitted = instances.values().any(|existing| existing == &lost);
                instances.insert(key.clone(), lost);
                if !already_emitted {
                    let ok = if let Ok(mut ob) = outbox.lock() {
                        ob.emit(
                            Event::Found(Found {
                                name: final_name,
                                service,
                                address,
                                port,
                                user,
                            }),
                            &mut send,
                        )
                    } else {
                        false
                    };
                    if !ok {
                        instances.remove(&key);
                    }
                }
            }
            Some("ItemRemove") => {
                let Ok((interface, protocol, name, _type_, domain, _flags)) =
                    msg.body().deserialize::<(i32, i32, String, String, String, u32)>()
                else {
                    continue;
                };
                let key = (
                    interface,
                    protocol,
                    service_idx,
                    name.to_ascii_lowercase(),
                    domain.to_ascii_lowercase(),
                );
                if let Some(lost) = instances.remove(&key)
                    && !instances.values().any(|existing| existing == &lost)
                    && let Ok(mut ob) = outbox.lock()
                {
                    ob.emit(Event::Lost(lost), &mut send);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_avahi_txt_handles_valid_edge_cases_and_cap() {
        let records = vec![
            b"u=alice".to_vec(),
            b"k=a=b".to_vec(),
            b"flag_without_equals".to_vec(),
            b"=empty_key".to_vec(),
            b"".to_vec(),
            b"username=bob\xff".to_vec(),
        ];
        assert_eq!(
            parse_avahi_txt(&records),
            vec![
                ("u".into(), "alice".into()),
                ("k".into(), "a=b".into()),
                ("username".into(), "bob\u{FFFD}".into()),
            ]
        );

        let many: Vec<Vec<u8>> = (0..50).map(|i| format!("k{i}=v{i}").into_bytes()).collect();
        let parsed = parse_avahi_txt(&many);
        assert_eq!(parsed.len(), MAX_TXT);
        assert_eq!(parsed[0], ("k0".into(), "v0".into()));
        assert_eq!(parsed[MAX_TXT - 1], ("k31".into(), "v31".into()));
    }

    #[test]
    fn unavailable_error_mentions_avahi_daemon() {
        let msg = unavailable_err("ServiceUnknown");
        assert!(msg.contains("avahi-daemon"), "{msg}");
    }

    #[test]
    fn browser_start_handles_avahi_presence_and_drops_cleanly() {
        let notify: Notify = Arc::new(|| {});
        match Browser::start(notify) {
            Ok(browser) => {
                let _ = browser.try_event();
                let start = std::time::Instant::now();
                drop(browser);
                assert!(start.elapsed() < std::time::Duration::from_secs(2));
            }
            Err(err) => {
                assert!(err.contains("avahi-daemon"), "{err}");
            }
        }
    }
}
