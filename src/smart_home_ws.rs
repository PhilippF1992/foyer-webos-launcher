//! Live Home Assistant WebSocket connection, registry room names, and services.
use crate::smart_home::{Entity, Update, parse_states};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::TcpStream,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use tungstenite::{self, Message, stream::MaybeTlsStream};

struct Registry {
    area_names: HashMap<String, String>,
    device_areas: HashMap<String, String>,
    entity_areas: HashMap<String, String>,
    entity_devices: HashMap<String, String>,
    /// entity_category diagnostic/config, hidden_by or disabled_by.
    hidden: std::collections::HashSet<String>,
}
impl Registry {
    fn new() -> Self {
        Self {
            area_names: HashMap::new(),
            device_areas: HashMap::new(),
            entity_areas: HashMap::new(),
            entity_devices: HashMap::new(),
            hidden: std::collections::HashSet::new(),
        }
    }
    fn update(&mut self, id: u64, list: &Value) {
        let Some(items) = list.as_array() else {
            return;
        };
        match id {
            3 => {
                self.area_names.clear();
                for item in items {
                    if let (Some(id), Some(name)) =
                        (item["area_id"].as_str(), item["name"].as_str())
                    {
                        self.area_names.insert(id.into(), name.into());
                    }
                }
            }
            4 => {
                self.device_areas.clear();
                for item in items {
                    if let (Some(id), Some(area)) = (item["id"].as_str(), item["area_id"].as_str())
                    {
                        self.device_areas.insert(id.into(), area.into());
                    }
                }
            }
            5 => {
                self.entity_areas.clear();
                self.entity_devices.clear();
                self.hidden.clear();
                for item in items {
                    if let Some(id) = item["entity_id"].as_str() {
                        if !item["entity_category"].is_null()
                            || !item["hidden_by"].is_null()
                            || !item["disabled_by"].is_null()
                        {
                            self.hidden.insert(id.into());
                        }
                        if let Some(area) = item["area_id"].as_str() {
                            self.entity_areas.insert(id.into(), area.into());
                        }
                        if let Some(device) = item["device_id"].as_str() {
                            self.entity_devices.insert(id.into(), device.into());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    fn attach_rooms(&self, entities: &mut [Entity]) {
        for entity in entities {
            entity.hidden = self.hidden.contains(&entity.id);
            let area = self.entity_areas.get(&entity.id).or_else(|| {
                self.entity_devices
                    .get(&entity.id)
                    .and_then(|id| self.device_areas.get(id))
            });
            if let Some(name) = area.and_then(|id| self.area_names.get(id)) {
                entity.area = name.clone();
            }
        }
    }
}
#[derive(Debug)]
struct Call {
    entity_id: String,
    service: String,
    data: Value,
}
pub struct LiveService {
    stop: Option<Arc<AtomicBool>>,
    commands: Option<Sender<Call>>,
    online: Arc<AtomicBool>,
}
impl LiveService {
    pub fn new() -> Self {
        Self {
            stop: None,
            commands: None,
            online: Arc::new(AtomicBool::new(false)),
        }
    }
    pub fn connected(&self) -> bool {
        self.online.load(Ordering::Relaxed)
    }
    pub fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
        self.commands = None;
        self.online.store(false, Ordering::Relaxed);
    }
    pub fn connect(&mut self, server: String, token: String, updates: Sender<Update>) {
        self.stop();
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        self.stop = Some(stop.clone());
        self.commands = Some(tx);
        let online = self.online.clone();
        thread::spawn(move || run(server, token, updates, rx, stop, online));
    }
    pub fn call(&self, entity_id: String, service: String, data: Value) -> bool {
        if !self.connected() {
            return false;
        }
        self.commands.as_ref().is_some_and(|tx| {
            tx.send(Call {
                entity_id,
                service,
                data,
            })
            .is_ok()
        })
    }
}
fn socket_address(server: &str) -> String {
    if let Some(rest) = server.strip_prefix("https://") {
        format!("wss://{rest}/api/websocket")
    } else if let Some(rest) = server.strip_prefix("http://") {
        format!("ws://{rest}/api/websocket")
    } else {
        String::new()
    }
}
fn write_json(
    socket: &mut tungstenite::WebSocket<MaybeTlsStream<TcpStream>>,
    value: Value,
) -> bool {
    socket.send(Message::Text(value.to_string().into())).is_ok()
}
/// Wake the read loop this often when the socket is quiet, so the keepalive
/// timers run and a pending coalesced broadcast is flushed shortly after its
/// interval ends.
const READ_TIMEOUT: Duration = Duration::from_millis(50);
/// Event-driven entity broadcasts rebuild every entity, so at most one is sent
/// per interval (Home Assistant can stream dozens of changes per second).
const BROADCAST_INTERVAL: Duration = Duration::from_millis(250);
/// A slow rebuild stretches the wait to twice its duration (<= 33% duty cycle),
/// but never beyond this, so one stall cannot freeze the tiles.
const MAX_BROADCAST_WAIT: Duration = Duration::from_secs(2);
fn timeout_socket(socket: &mut tungstenite::WebSocket<MaybeTlsStream<TcpStream>>) {
    match socket.get_mut() {
        MaybeTlsStream::Plain(s) => {
            let _ = s.set_read_timeout(Some(READ_TIMEOUT));
        }
        MaybeTlsStream::Rustls(s) => {
            let _ = s.sock.set_read_timeout(Some(READ_TIMEOUT));
        }
        _ => {}
    }
}
/// Leading-edge throttle: the first change after a quiet period is sent at
/// once, changes inside the interval are folded into one send when it ends.
/// The interval counts from when the previous broadcast finished and grows to
/// twice the rebuild time when that is slow, so a slow device keeps idle time.
struct Coalesce {
    interval: Duration,
    wait: Duration,
    last: Option<Instant>,
    dirty: bool,
}
impl Coalesce {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            wait: interval,
            last: None,
            dirty: false,
        }
    }
    fn mark_dirty(&mut self) {
        self.dirty = true;
    }
    /// True when there is an unsent change and the interval since the last
    /// broadcast has elapsed (or nothing was sent yet).
    fn due(&self, now: Instant) -> bool {
        self.dirty
            && self
                .last
                .is_none_or(|last| now.saturating_duration_since(last) >= self.wait)
    }
    /// Record that the current state was just broadcast.
    fn sent(&mut self, now: Instant) {
        self.sent_took(now, now);
    }
    /// Record a broadcast that started at `started` and finished at `finished`.
    fn sent_took(&mut self, started: Instant, finished: Instant) {
        let took = finished.saturating_duration_since(started);
        self.wait = self.interval.max(took * 2).min(MAX_BROADCAST_WAIT);
        self.last = Some(finished);
        self.dirty = false;
    }
    /// Run `send` if a broadcast is due. The wait starts when `send` returns.
    fn flush(&mut self, mut clock: impl FnMut() -> Instant, send: impl FnOnce()) {
        let started = clock();
        if self.due(started) {
            send();
            self.sent_took(started, clock());
        }
    }
}
fn update_entities(data: &Value, entities: &mut HashMap<String, Value>) -> bool {
    let Some(map) = data.as_object() else {
        return false;
    };
    let mut changed = false;
    if let Some(added) = map.get("a").and_then(Value::as_object) {
        for (id, val) in added {
            let attrs = val.get("a").cloned().unwrap_or_else(|| json!({}));
            entities.insert(id.clone(),json!({"entity_id":id,"state":val.get("s").and_then(Value::as_str).unwrap_or("unknown"),"attributes":attrs}));
            changed = true;
        }
    }
    if let Some(removed) = map.get("r").and_then(Value::as_array) {
        for id in removed.iter().filter_map(Value::as_str) {
            changed |= entities.remove(id).is_some();
        }
    }
    if let Some(modified) = map.get("c").and_then(Value::as_object) {
        for (id, delta) in modified {
            let Some(entry) = entities.get_mut(id) else {
                continue;
            };
            if let Some(state) = delta.get("+").and_then(|add| add.get("s")) {
                entry["state"] = state.clone();
            }
            if !entry["attributes"].is_object() {
                entry["attributes"] = json!({});
            }
            if let Some(attrs) = entry["attributes"].as_object_mut() {
                if let Some(new) = delta
                    .get("+")
                    .and_then(|add| add.get("a"))
                    .and_then(Value::as_object)
                {
                    for (key, value) in new {
                        attrs.insert(key.clone(), value.clone());
                    }
                }
                if let Some(old) = delta
                    .get("-")
                    .and_then(|remove| remove.get("a"))
                    .and_then(Value::as_array)
                {
                    for key in old.iter().filter_map(Value::as_str) {
                        attrs.remove(key);
                    }
                }
            }
            changed = true;
        }
    }
    changed
}
fn broadcast_entities(
    entities: &HashMap<String, Value>,
    rooms: &Registry,
    updates: &Sender<Update>,
) {
    let raw = Value::Array(entities.values().cloned().collect()).to_string();
    if let Ok(mut parsed) = parse_states(&raw) {
        rooms.attach_rooms(&mut parsed);
        let _ = updates.send(Update::States(parsed));
    }
}
fn run(
    server: String,
    token: String,
    updates: Sender<Update>,
    calls: Receiver<Call>,
    stop: Arc<AtomicBool>,
    online: Arc<AtomicBool>,
) {
    let address = socket_address(&server);
    let mut delay = 1u64;
    while !stop.load(Ordering::Relaxed) {
        let connection = tungstenite::connect(address.as_str());
        if let Ok((mut socket, _response)) = connection {
            delay = 1;
            timeout_socket(&mut socket);
            let mut authenticated = false;
            let mut entities = HashMap::new();
            let mut rooms = Registry::new();
            let mut next_id = 10u64;
            let mut last_ping = Instant::now();
            let mut last_receive = Instant::now();
            let mut coalesce = Coalesce::new(BROADCAST_INTERVAL);
            loop {
                if stop.load(Ordering::Relaxed) {
                    let _ = socket.close(None);
                    break;
                }
                // Always the latest map, never an older snapshot.
                coalesce.flush(Instant::now, || {
                    broadcast_entities(&entities, &rooms, &updates)
                });
                if authenticated {
                    while let Ok(call) = calls.try_recv() {
                        if let Some((domain, _)) = call.entity_id.split_once('.') {
                            next_id += 1;
                            if !write_json(
                                &mut socket,
                                json!({"id":next_id,"type":"call_service","domain":domain,"service":call.service,"target":{"entity_id":call.entity_id},"service_data":call.data}),
                            ) {
                                break;
                            }
                        }
                    }
                    if last_ping.elapsed() >= Duration::from_secs(25) {
                        next_id += 1;
                        if !write_json(&mut socket, json!({"id":next_id,"type":"ping"})) {
                            break;
                        }
                        last_ping = Instant::now();
                    }
                }
                if authenticated && last_receive.elapsed() > Duration::from_secs(75) {
                    break;
                }
                let incoming = match socket.read() {
                    Ok(message) => message,
                    Err(tungstenite::Error::Io(ref e))
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => break,
                };
                last_receive = Instant::now();
                let Message::Text(text) = incoming else {
                    continue;
                };
                let Ok(value) = serde_json::from_str::<Value>(text.as_str()) else {
                    continue;
                };
                let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
                match kind {
                    "auth_required" => {
                        if !write_json(&mut socket, json!({"type":"auth","access_token":token})) {
                            break;
                        }
                    }
                    "auth_ok" => {
                        authenticated = true;
                        online.store(true, Ordering::Relaxed);
                        let _ = updates.send(Update::Connected);
                        for (id, kind) in [
                            (1, "subscribe_entities"),
                            (2, "get_states"),
                            (3, "config/area_registry/list"),
                            (4, "config/device_registry/list"),
                            (5, "config/entity_registry/list"),
                        ] {
                            if !write_json(&mut socket, json!({"id":id,"type":kind})) {
                                break;
                            }
                        }
                    }
                    "auth_invalid" => {
                        let _ = updates.send(Update::Error(
                            "Home Assistant authentication expired".into(),
                        ));
                        break;
                    }
                    "event" if value.get("id").and_then(Value::as_u64) == Some(1) => {
                        if update_entities(&value["event"], &mut entities) {
                            // Sent at the top of the loop when the interval allows.
                            coalesce.mark_dirty();
                        }
                    }
                    "result" => {
                        let id = value.get("id").and_then(Value::as_u64).unwrap_or(0);
                        if value.get("success").and_then(Value::as_bool) == Some(true) {
                            if id == 2 {
                                if let Some(list) = value["result"].as_array() {
                                    entities.clear();
                                    for item in list {
                                        if let Some(id) = item["entity_id"].as_str() {
                                            entities.insert(id.into(), item.clone());
                                        }
                                    }
                                }
                            } else if (3..=5).contains(&id) {
                                rooms.update(id, &value["result"]);
                            }
                            if (2..=5).contains(&id) {
                                broadcast_entities(&entities, &rooms, &updates);
                                coalesce.sent(Instant::now());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        online.store(false, Ordering::Relaxed);
        if !stop.load(Ordering::Relaxed) {
            let _ = updates.send(Update::Offline);
            for _ in 0..delay * 10 {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
            // Home Assistant is on the LAN: after a restart, come back within seconds.
            delay = (delay * 2).min(10);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn websocket_endpoint_and_delta() {
        assert_eq!(
            socket_address("https://ha.local"),
            "wss://ha.local/api/websocket"
        );
        assert_eq!(
            socket_address("http://ha.local:8123"),
            "ws://ha.local:8123/api/websocket"
        );
        let mut data = HashMap::new();
        assert!(update_entities(
            &json!({"a":{
                "light.desk":{"s":"on","a":{"brightness":200,"color_mode":"hs"},"c":"ctx1","lc":1.0,"lu":1.0},
                "light.lamp":{"s":"on","a":{}}
            }}),
            &mut data
        ));
        assert_eq!(data["light.desk"]["state"], "on");
        assert_eq!(data["light.desk"]["attributes"]["brightness"], 200);
        // Compressed change: new state in "+".s, attributes merged from "+".a,
        // attribute keys removed through "-".a.
        assert!(update_entities(
            &json!({"c":{"light.desk":{
                "+":{"s":"off","a":{"brightness":0,"friendly_name":"Desk"},"c":"ctx2","lu":2.0},
                "-":{"a":["color_mode"]}
            }}}),
            &mut data
        ));
        assert_eq!(data["light.desk"]["state"], "off");
        assert_eq!(data["light.desk"]["attributes"]["brightness"], 0);
        assert_eq!(data["light.desk"]["attributes"]["friendly_name"], "Desk");
        assert!(data["light.desk"]["attributes"].get("color_mode").is_none());
        assert_eq!(data["light.lamp"]["state"], "on");
        // A change without a new state keeps the current one.
        assert!(update_entities(
            &json!({"c":{"light.desk":{"+":{"a":{"brightness":5}}}}}),
            &mut data
        ));
        assert_eq!(data["light.desk"]["state"], "off");
        assert_eq!(data["light.desk"]["attributes"]["brightness"], 5);
        // Removing an unknown entity is not a change.
        assert!(!update_entities(&json!({"r":["light.ghost"]}), &mut data));
        // Changes for unknown entities are ignored.
        assert!(!update_entities(
            &json!({"c":{"light.ghost":{"+":{"s":"on"}}}}),
            &mut data
        ));
        assert!(!data.contains_key("light.ghost"));
        // Later events add, change and remove entities together.
        assert!(update_entities(
            &json!({
                "a":{"switch.fan":{"s":"on","a":{"friendly_name":"Fan"}}},
                "r":["light.lamp"],
                "c":{"light.desk":{"+":{"s":"on"}}}
            }),
            &mut data
        ));
        assert_eq!(data["switch.fan"]["state"], "on");
        assert_eq!(data["switch.fan"]["attributes"]["friendly_name"], "Fan");
        assert!(!data.contains_key("light.lamp"));
        assert_eq!(data["light.desk"]["state"], "on");
        assert!(update_entities(
            &json!({"r":["light.desk","switch.fan"]}),
            &mut data
        ));
        assert!(data.is_empty());
    }
    #[test]
    fn rooms_from_registries() {
        let mut r = Registry::new();
        r.update(3, &json!([{"area_id":"lounge","name":"Living Room"}]));
        r.update(4, &json!([{"id":"d1","area_id":"lounge"}]));
        r.update(5, &json!([{"entity_id":"light.desk","device_id":"d1"}]));
        let mut entities = parse_states(
            &json!([{"entity_id":"light.desk","state":"on","attributes":{}}]).to_string(),
        )
        .unwrap();
        r.attach_rooms(&mut entities);
        assert_eq!(entities[0].area, "Living Room");
        assert!(!entities[0].hidden);
    }
    #[test]
    fn registry_marks_diagnostic_hidden_and_disabled() {
        let mut r = Registry::new();
        r.update(
            5,
            &json!([
                {"entity_id":"switch.led","entity_category":"config"},
                {"entity_id":"sensor.rssi","entity_category":"diagnostic"},
                {"entity_id":"light.old","disabled_by":"user"},
                {"entity_id":"light.attic","hidden_by":"user"},
                {"entity_id":"light.desk","entity_category":null}
            ]),
        );
        let mut entities = parse_states(
            &json!([
                {"entity_id":"switch.led","state":"on"},
                {"entity_id":"sensor.rssi","state":"-60"},
                {"entity_id":"light.old","state":"off"},
                {"entity_id":"light.attic","state":"off"},
                {"entity_id":"light.desk","state":"on"}
            ])
            .to_string(),
        )
        .unwrap();
        r.attach_rooms(&mut entities);
        let hidden: Vec<_> = entities
            .iter()
            .filter(|e| e.hidden)
            .map(|e| &e.id)
            .collect();
        assert_eq!(
            hidden,
            ["switch.led", "sensor.rssi", "light.old", "light.attic"]
        );
    }
    #[test]
    fn coalesce_first_change_is_immediate() {
        let t0 = Instant::now();
        let mut c = Coalesce::new(BROADCAST_INTERVAL);
        assert!(!c.due(t0), "nothing to send while clean");
        c.mark_dirty();
        assert!(c.due(t0), "first change goes out at once");
    }
    #[test]
    fn coalesce_folds_a_burst_into_one_flush_at_the_interval() {
        let t0 = Instant::now();
        let mut c = Coalesce::new(BROADCAST_INTERVAL);
        c.mark_dirty();
        c.sent(t0);
        // 20 more changes inside the interval stay pending.
        for ms in 1..=20 {
            c.mark_dirty();
            assert!(!c.due(t0 + Duration::from_millis(ms)));
        }
        assert!(!c.due(t0 + BROADCAST_INTERVAL - Duration::from_millis(1)));
        // One flush at the boundary, then clean again.
        assert!(c.due(t0 + BROADCAST_INTERVAL));
        c.sent(t0 + BROADCAST_INTERVAL);
        assert!(!c.due(t0 + BROADCAST_INTERVAL * 3));
    }
    #[test]
    fn coalesce_is_immediate_again_after_quiet_time() {
        let t0 = Instant::now();
        let mut c = Coalesce::new(BROADCAST_INTERVAL);
        c.mark_dirty();
        c.sent(t0);
        c.mark_dirty();
        assert!(c.due(t0 + BROADCAST_INTERVAL * 4));
    }
    #[test]
    fn coalesce_flushes_only_when_dirty_and_sent_clears_dirty() {
        let t0 = Instant::now();
        let mut c = Coalesce::new(BROADCAST_INTERVAL);
        c.sent(t0);
        assert!(!c.due(t0 + BROADCAST_INTERVAL * 10), "clean: no flush");
        c.mark_dirty();
        assert!(c.due(t0 + BROADCAST_INTERVAL));
        c.sent(t0 + BROADCAST_INTERVAL);
        assert!(!c.due(t0 + BROADCAST_INTERVAL * 10), "sent() clears dirty");
    }
    #[test]
    fn coalesce_survives_a_clock_that_looks_earlier() {
        let t0 = Instant::now();
        let mut c = Coalesce::new(BROADCAST_INTERVAL);
        c.sent(t0 + Duration::from_secs(1));
        c.mark_dirty();
        assert!(!c.due(t0));
    }
    #[test]
    fn coalesce_interval_starts_when_the_broadcast_finishes() {
        let t0 = Instant::now();
        let clock = std::cell::Cell::new(t0);
        let mut c = Coalesce::new(BROADCAST_INTERVAL);
        c.mark_dirty();
        let mut sends = 0;
        // A slow rebuild: the broadcast takes 300 ms.
        c.flush(
            || clock.get(),
            || {
                sends += 1;
                clock.set(t0 + Duration::from_millis(300));
            },
        );
        assert_eq!(sends, 1);
        // Changes that arrived while it ran are not due right away ...
        c.mark_dirty();
        let finished = t0 + Duration::from_millis(300);
        assert!(!c.due(finished));
        assert!(!c.due(finished + BROADCAST_INTERVAL - Duration::from_millis(1)));
        // ... only one full interval (here twice the rebuild time) after it ended.
        assert!(c.due(finished + Duration::from_millis(600)));
    }
    #[test]
    fn coalesce_flush_sends_only_when_due() {
        let t0 = Instant::now();
        let mut c = Coalesce::new(BROADCAST_INTERVAL);
        let mut sends = 0;
        c.flush(|| t0, || sends += 1);
        assert_eq!(sends, 0, "clean");
        c.mark_dirty();
        c.flush(|| t0, || sends += 1);
        c.mark_dirty();
        c.flush(|| t0 + Duration::from_millis(10), || sends += 1);
        assert_eq!(sends, 1, "second change waits for the interval");
        c.flush(|| t0 + BROADCAST_INTERVAL, || sends += 1);
        assert_eq!(sends, 2);
    }
    #[test]
    fn coalesce_wait_adapts_to_slow_rebuilds_and_is_capped() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut c = Coalesce::new(BROADCAST_INTERVAL);
        // Fast rebuild: the base interval.
        c.mark_dirty();
        c.sent_took(t0, t0 + ms(30));
        c.mark_dirty();
        assert!(!c.due(t0 + ms(30) + ms(249)));
        assert!(c.due(t0 + ms(30) + ms(250)));
        // 400 ms rebuild: idle for twice that (duty cycle <= 33%).
        c.sent_took(t0, t0 + ms(400));
        c.mark_dirty();
        assert!(!c.due(t0 + ms(400) + ms(799)));
        assert!(c.due(t0 + ms(400) + ms(800)));
        // A huge stall is capped.
        c.sent_took(t0, t0 + Duration::from_secs(10));
        c.mark_dirty();
        assert!(c.due(t0 + Duration::from_secs(10) + MAX_BROADCAST_WAIT));
        // And it recovers once rebuilds are fast again.
        c.sent_took(t0, t0 + ms(20));
        c.mark_dirty();
        assert!(c.due(t0 + ms(20) + BROADCAST_INTERVAL));
    }
    /// A minimal Home Assistant: authenticates, answers the start-up requests,
    /// then streams `events` rapid `subscribe_entities` changes.
    fn fake_home_assistant(listener: std::net::TcpListener, events: u32) {
        // Never block forever when the client does not connect.
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "the client never connected");
                    thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("accept failed: {e}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        let send = |ws: &mut tungstenite::WebSocket<TcpStream>, v: Value| {
            ws.send(Message::Text(v.to_string().into())).unwrap();
        };
        send(&mut ws, json!({"type":"auth_required"}));
        ws.read().unwrap(); // auth
        send(&mut ws, json!({"type":"auth_ok"}));
        for _ in 0..5 {
            ws.read().unwrap(); // the five start-up requests
        }
        send(
            &mut ws,
            json!({"id":2,"type":"result","success":true,"result":[
                {"entity_id":"sensor.counter","state":"0","attributes":{}},
                {"entity_id":"light.desk","state":"on","attributes":{}}
            ]}),
        );
        for id in 3..=5 {
            send(
                &mut ws,
                json!({"id":id,"type":"result","success":true,"result":[]}),
            );
        }
        for n in 1..=events {
            send(
                &mut ws,
                json!({"id":1,"type":"event","event":{"c":{"sensor.counter":{"+":{"s":n.to_string()}}}}}),
            );
            thread::sleep(Duration::from_millis(3));
        }
        // Stay connected until the client hangs up.
        while ws.read().is_ok() {}
    }
    #[test]
    fn rapid_events_are_coalesced_into_few_broadcasts_with_the_latest_state() {
        const EVENTS: u32 = 200;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let ha = thread::spawn(move || fake_home_assistant(listener, EVENTS));
        let (tx, rx) = mpsc::channel();
        let (_calls, calls) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let online = Arc::new(AtomicBool::new(false));
        let client = {
            let (stop, online) = (stop.clone(), online.clone());
            thread::spawn(move || run(server, "token".into(), tx, calls, stop, online))
        };
        let mut broadcasts = 0;
        let mut last = String::new();
        let started = Instant::now();
        let deadline = started + Duration::from_secs(10);
        while last != EVENTS.to_string() && Instant::now() < deadline {
            if let Ok(Update::States(list)) = rx.recv_timeout(Duration::from_millis(100)) {
                broadcasts += 1;
                last = list
                    .iter()
                    .find(|e| e.id == "sensor.counter")
                    .map(|e| e.state.clone())
                    .unwrap_or_default();
            }
        }
        let elapsed = started.elapsed();
        stop.store(true, Ordering::Relaxed);
        client.join().unwrap();
        ha.join().expect("the fake Home Assistant failed");
        assert_eq!(last, EVENTS.to_string(), "the final state is the latest");
        // 4 start-up broadcasts plus about one per 250 ms of elapsed time (a
        // slow runner stretches the burst); 200 without coalescing.
        let allowed = 4 + elapsed.as_millis() as u32 / 250 + 3;
        assert!(
            broadcasts <= allowed && broadcasts < EVENTS / 2,
            "{broadcasts} broadcasts for {EVENTS} events in {elapsed:?} (allowed {allowed})"
        );
    }
}
