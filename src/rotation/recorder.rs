//! Keeps the events of the fights played, names them for the meter, and writes recordings.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::builds::{
    self, EnemyExport, LiveAvatar, PartyMemberExport, PlayerBuilds,
};
use super::data::Data;
use super::events::{
    ActiveModSnapshot, AvatarFacts, Event, GfvAction, GfvSnapshot, InitialSnapshot, ModAction,
    Seen, Target, TelemetryEvent, Tracked, Tracker,
};
use super::meter::{self, Names, Row, RowKind};
use super::table::HitTable;

/// The most hits and casts kept. Left recording for hours of play, the oldest go.
const MAX_EVENTS: usize = 100_000;
/// The most telemetry events kept; older entries fold into `initial` if exceeded.
const MAX_TELEMETRY: usize = 200_000;

pub struct Recorder {
    tracker: Tracker,
    table: HitTable,
    /// Which publication of the game data the profile and the table are (see `data`).
    data_serial: u64,
    recording: bool,
    /// Client packets the capture missed since it started: hits may be missing with them.
    lost_packets: u64,

    events: Vec<(f64, u64, Event)>,
    /// State-change telemetry (`switch`, `mod`, `gfv`) kept separately from meter `events`/`rows`.
    telemetry: Vec<(f64, u64, TelemetryEvent)>,
    /// Pre-recording snapshot captured when recording starts or after `clear()`.
    initial: Option<InitialSnapshot>,
    /// Monotonic sequence number preserving wire order across `events` and `telemetry`.
    seq: u64,
    /// What each event came to, and its name: made when asked for. Those of the current
    /// connection are made again when it says something that changes them.
    seen: Vec<Seen>,
    rows: Vec<Row>,
    /// Events before this belong to an earlier connection: its entities are gone, so what
    /// they came to stays as it was.
    session_start: usize,
    /// The tracker's revision the current connection's rows were made with.
    built: u64,
    /// The avatars of the connections that have ended.
    past_avatars: Vec<AvatarFacts>,
    /// Live avatar states of earlier connections kept across a recording.
    past_live_avatars: HashMap<u64, LiveAvatar>,
    /// Monster levels of earlier connections kept across a recording.
    past_monster_levels: HashMap<u64, u32>,
    /// Full player character + inventory snapshot synced from `PlayerData` (persists across `clear`).
    player_builds: PlayerBuilds,
}

impl Recorder {
    /// A recorder with the newest game data at hand.
    pub fn new() -> Result<Self> {
        Ok(Self::with(Data::at_hand()?))
    }

    pub fn with(data: Data) -> Self {
        Self {
            tracker: Tracker::new(data.profile),
            table: data.table,
            data_serial: data.serial,
            recording: true,
            lost_packets: 0,
            events: Vec::new(),
            telemetry: Vec::new(),
            initial: None,
            seq: 0,
            seen: Vec::new(),
            rows: Vec::new(),
            session_start: 0,
            built: 0,
            past_avatars: Vec::new(),
            past_live_avatars: HashMap::new(),
            past_monster_levels: HashMap::new(),
            player_builds: PlayerBuilds::default(),
        }
    }

    /// Takes newer game data. The traffic is read with its profile from here on, and the
    /// current connection's events are named again with its table. What a recording says of
    /// them does not depend on the table.
    pub fn set_data(&mut self, data: Data) {
        self.tracker.set_profile(data.profile);
        self.table = data.table;
        self.data_serial = data.serial;
        self.seen.truncate(self.session_start);
        self.rows.truncate(self.session_start);
    }

    /// The game version the profile was made for.
    pub fn game_version(&self) -> &str {
        self.tracker.game_version()
    }

    /// Which publication of the game data is in use.
    pub fn data_serial(&self) -> u64 {
        self.data_serial
    }

    pub fn is_recording(&self) -> bool {
        self.recording
    }

    /// While not recording, hits and casts are not kept, but entities are still followed so a
    /// later hit can be explained.
    pub fn set_recording(&mut self, recording: bool) {
        if recording && !self.recording && self.events.is_empty() && self.telemetry.is_empty() {
            self.initial = Some(self.tracker.snapshot());
        }
        self.recording = recording;
    }

    pub fn lost_packets(&self) -> u64 {
        self.lost_packets
    }

    pub fn set_lost_packets(&mut self, lost: u64) {
        self.lost_packets = lost;
    }

    /// Updates the player character & inventory snapshot used to embed party builds on export.
    pub fn set_player_builds(&mut self, builds: PlayerBuilds) {
        self.player_builds = builds;
    }

    /// Unpacks a `UnionCmdNotify` body into its inner `(cmd_id, body)` slices using the active profile.
    pub fn unpack_union<'a>(&self, cmd_id: u16, body: &'a [u8]) -> Option<Vec<(u16, &'a [u8])>> {
        self.tracker.unpack_union(cmd_id, body)
    }

    /// Forgets the recorded hits and casts. What is known about the entities is kept.
    pub fn clear(&mut self) {
        self.events.clear();
        self.seen.clear();
        self.rows.clear();
        self.past_avatars.clear();
        self.past_live_avatars.clear();
        self.past_monster_levels.clear();
        self.telemetry.clear();
        self.initial = if self.recording {
            Some(self.tracker.snapshot())
        } else {
            None
        };
        self.session_start = 0;
    }

    /// The game connected anew: its entity ids start over.
    pub fn new_connection(&mut self) {
        self.refresh();
        self.past_avatars.extend(self.tracker.avatars());
        self.past_live_avatars.extend(self.tracker.live_avatars());
        self.past_monster_levels
            .extend(self.tracker.monster_levels());
        self.session_start = self.events.len();
        if self.events.is_empty() {
            self.telemetry.clear();
            self.initial = None;
        }
        self.tracker.new_connection();
        self.built = self.tracker.revision();
    }

    /// A client to server command, with the time it was captured at in seconds.
    pub fn on_command(&mut self, cmd_id: u16, body: &[u8], t: f64) {
        for item in self.tracker.on_command(cmd_id, body) {
            match item {
                Tracked::Event(event) => self.keep(t, event),
                Tracked::Telemetry(ev) => self.keep_telemetry(t, ev),
            }
        }
    }

    /// A server to client command: learns avatar abilities synced directly by the server,
    /// tracks active avatar switches, and applies live equipment swaps.
    pub fn on_server_command(&mut self, cmd_id: u16, body: &[u8], t: f64) {
        for ev in self.tracker.on_server_command(cmd_id, body) {
            self.keep_telemetry(t, ev);
        }
        for change in self.tracker.take_equip_changes() {
            self.player_builds.apply_equip_change(&change);
        }
    }

    fn next_seq(&mut self) -> u64 {
        let seq = self.seq;
        self.seq += 1;
        seq
    }

    fn keep(&mut self, t: f64, event: Event) {
        if !self.recording {
            return;
        }
        if self.events.len() >= MAX_EVENTS {
            // A tenth at a time, so this is not done for every event from here on.
            let dropped = MAX_EVENTS / 10;
            self.events.drain(..dropped);
            self.seen.drain(..dropped.min(self.seen.len()));
            self.rows.drain(..dropped.min(self.rows.len()));
            self.session_start = self.session_start.saturating_sub(dropped);
        }
        let seq = self.next_seq();
        self.events.push((t, seq, event));
    }

    fn keep_telemetry(&mut self, t: f64, event: TelemetryEvent) {
        if !self.recording {
            return;
        }
        if self.telemetry.len() >= MAX_TELEMETRY {
            let dropped = MAX_TELEMETRY / 10;
            let mut folded = FoldedInitial::from_snapshot(self.initial.as_ref());
            for (_, _, ev) in self.telemetry.drain(..dropped) {
                folded.apply(&ev);
            }
            self.initial = Some(folded.into_snapshot());
        }
        let seq = self.next_seq();
        self.telemetry.push((t, seq, event));
    }

    /// Makes the rows of the events that have none yet. A character identified late, or a
    /// gadget's numbering settled, changes rows made earlier: then the current connection's
    /// rows are all made again.
    fn refresh(&mut self) {
        if self.built != self.tracker.revision() {
            self.seen.truncate(self.session_start);
            self.rows.truncate(self.session_start);
            self.built = self.tracker.revision();
        }
        if self.rows.len() == self.events.len() {
            return;
        }

        let avatars = self.tracker.avatars();
        let names = Names::new(&self.table, &avatars, self.tracker.gadget_hits());
        let (seen, rows): (Vec<Seen>, Vec<Row>) = self.events[self.rows.len()..]
            .iter()
            .map(|(t, _, event)| {
                let seen = self.tracker.seen(event);
                let row = names.row(*t, event, &seen);
                (seen, row)
            })
            .unzip();
        self.seen.extend(seen);
        self.rows.extend(rows);
    }

    /// Everything recorded, oldest first.
    pub fn rows(&mut self) -> &[Row] {
        self.refresh();
        &self.rows
    }

    /// The recording as a `gi-rotation` file.
    ///
    /// The file says of every hit only what the game said: who dealt it, for how much, and
    /// what it named as its source. Which talent that is, is for the reader to work out from
    /// game data, so a file stays good when that data is corrected. The names the meter gave
    /// (`who`, `what`) are in it as notes for people. Version 3 adds active-avatar switches,
    /// filtered modifier lifecycle events, deduplicated GlobalFloatValue updates, and an
    /// optional `initial` snapshot of pre-recording state. Times count from the first event.
    pub fn export(&mut self) -> String {
        self.refresh();
        let origin = self
            .events
            .first()
            .map(|event| event.0)
            .or_else(|| self.telemetry.first().map(|ev| ev.0))
            .unwrap_or(0.0);
        let seconds = |t: f64| ((t - origin) * 1000.0).round() / 1000.0;

        let mut entities: HashSet<u64> = HashSet::new();
        let mut folded = FoldedInitial::from_snapshot(self.initial.as_ref());
        let mut merged: Vec<(f64, u64, Value)> =
            Vec::with_capacity(self.events.len() + self.telemetry.len());

        for index in 0..self.events.len() {
            let (t, seq, event) = &self.events[index];
            let (seen, row) = (&self.seen[index], &self.rows[index]);
            entities.insert(seen.who);
            entities.extend(&seen.contributors);

            let mut item = match event {
                Event::Cast { skill, .. } => json!({
                    "type": "cast",
                    "t": seconds(*t),
                    "entity": seen.who,
                    "skill": skill,
                }),
                Event::Hit(hit) => {
                    let mut item = match &seen.origin {
                        Some(origin) => serde_json::to_value(origin).expect("plain data"),
                        None => json!({}),
                    };
                    item["type"] = json!("hit");
                    item["t"] = json!(seconds(*t));
                    item["attacker"] = json!(seen.who);
                    item["damage"] = json!((f64::from(hit.damage) * 10.0).round() / 10.0);
                    item["crit"] = json!(hit.crit);
                    item["element"] = json!(hit.element_name());
                    if let Some(reaction) = hit.reaction {
                        item["reaction"] = json!(reaction);
                    }
                    if !seen.contributors.is_empty() {
                        item["contributors"] = json!(seen.contributors);
                    }
                    item["what"] = json!(row.what);
                    item
                }
            };
            if row.kind == RowKind::Hit || row.avatar != 0 {
                item["who"] = json!(row.character);
            }
            merged.push((*t, *seq, item));
        }

        for (t, seq, ev) in &self.telemetry {
            if *t < origin {
                folded.apply(ev);
                continue;
            }
            let item = match ev {
                TelemetryEvent::Switch { entity } => {
                    entities.insert(*entity);
                    json!({
                        "type": "switch",
                        "t": seconds(*t),
                        "entity": entity,
                    })
                }
                TelemetryEvent::Mod {
                    act,
                    target,
                    ability,
                    mod_local,
                    caster,
                    ..
                } => {
                    if let Some(id) = target.entity() {
                        entities.insert(id);
                    }
                    let mut obj = Map::new();
                    obj.insert("type".into(), json!("mod"));
                    obj.insert("t".into(), json!(seconds(*t)));
                    obj.insert("act".into(), json!(act));
                    obj.insert("target".into(), json!(target));
                    obj.insert("ability".into(), json!(ability));
                    obj.insert("mod".into(), json!(mod_local));
                    if let Some(caster) = *caster
                        && caster != *target
                    {
                        if let Some(id) = caster.entity() {
                            entities.insert(id);
                        }
                        obj.insert("caster".into(), json!(caster));
                    }
                    Value::Object(obj)
                }
                TelemetryEvent::Gfv {
                    act,
                    target,
                    ability,
                    key,
                    val,
                } => {
                    if let Some(id) = target.entity() {
                        entities.insert(id);
                    }
                    let mut obj = Map::new();
                    obj.insert("type".into(), json!("gfv"));
                    obj.insert("t".into(), json!(seconds(*t)));
                    obj.insert("act".into(), json!(act));
                    obj.insert("target".into(), json!(target));
                    obj.insert("ability".into(), json!(ability));
                    obj.insert("key".into(), json!(key));
                    if let Some(v) = *val {
                        obj.insert("val".into(), json!(round_gfv(v)));
                    }
                    Value::Object(obj)
                }
            };
            merged.push((*t, *seq, item));
        }

        merged.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let events: Vec<Value> = merged.into_iter().map(|(_, _, item)| item).collect();

        let effective_initial = folded.into_snapshot();
        let initial = initial_to_json(&effective_initial, &mut entities);

        let avatars: Vec<AvatarFacts> = self
            .past_avatars
            .iter()
            .cloned()
            .chain(self.tracker.avatars())
            .filter(|facts| entities.contains(&facts.entity))
            .collect();

        let facts_by_entity: HashMap<u64, &AvatarFacts> =
            avatars.iter().map(|facts| (facts.entity, facts)).collect();
        let mut recorded_order: Vec<u64> = Vec::new();
        let mut seen_recorded: HashSet<u64> = HashSet::new();
        let mut push_recorded = |entity: u64| {
            if seen_recorded.insert(entity) {
                recorded_order.push(entity);
            }
        };
        for seen in &self.seen {
            push_recorded(seen.who);
            for &contributor in &seen.contributors {
                push_recorded(contributor);
            }
        }
        if let Some(active) = effective_initial.active {
            push_recorded(active);
        }
        for facts in &avatars {
            push_recorded(facts.entity);
        }
        let recorded_entities: Vec<(u64, Option<(u32, u32)>)> = recorded_order
            .into_iter()
            .map(|entity| {
                let identified = facts_by_entity
                    .get(&entity)
                    .and_then(|facts| meter::identify(&self.table, facts));
                (entity, identified)
            })
            .collect();

        let mut live_avatars = self.past_live_avatars.clone();
        live_avatars.extend(self.tracker.live_avatars());
        let scene_team = self.tracker.scene_team();
        let party = builds::resolve_party(
            &recorded_entities,
            &live_avatars,
            &scene_team,
            &self.player_builds,
        );

        let mut monster_levels = self.past_monster_levels.clone();
        monster_levels.extend(self.tracker.monster_levels());
        let mut level_counts: HashMap<u32, (usize, usize)> = HashMap::new();
        for (idx, seen) in self.seen.iter().enumerate() {
            if seen.target != 0
                && let Some(&level) = monster_levels.get(&seen.target)
                && level > 0
            {
                let entry = level_counts.entry(level).or_insert((0, idx));
                entry.0 += 1;
            }
        }
        let enemy = level_counts
            .into_iter()
            .max_by_key(|&(_, (count, first_idx))| (count, std::cmp::Reverse(first_idx)))
            .map(|(level, _)| EnemyExport { level });

        let export = Export {
            format: "gi-rotation",
            version: 3,
            source: format!(
                "irminsul {}, data {} of game data {}",
                env!("CARGO_PKG_VERSION"),
                self.data_serial,
                self.table
                    .revision
                    .get(..12)
                    .unwrap_or(&self.table.revision),
            ),
            game: self.tracker.game_version(),
            avatars,
            party,
            enemy,
            initial,
            events,
        };
        serde_json::to_string(&export).expect("a recording is plain data")
    }
}

fn round_gfv(val: f32) -> f64 {
    (f64::from(val) * 100_000.0).round() / 100_000.0
}

fn initial_to_json(snapshot: &InitialSnapshot, entities: &mut HashSet<u64>) -> Option<Value> {
    if snapshot.active.is_none() && snapshot.mods.is_empty() && snapshot.gfvs.is_empty() {
        return None;
    }
    let mut obj = Map::new();
    if let Some(active) = snapshot.active {
        entities.insert(active);
        obj.insert("active".into(), json!(active));
    }
    if !snapshot.mods.is_empty() {
        let mods: Vec<Value> = snapshot
            .mods
            .iter()
            .map(|m| {
                if let Some(id) = m.target.entity() {
                    entities.insert(id);
                }
                let mut item = Map::new();
                item.insert("target".into(), json!(m.target));
                item.insert("ability".into(), json!(m.ability));
                item.insert("mod".into(), json!(m.mod_local));
                if let Some(caster) = m.caster
                    && caster != m.target
                {
                    if let Some(id) = caster.entity() {
                        entities.insert(id);
                    }
                    item.insert("caster".into(), json!(caster));
                }
                Value::Object(item)
            })
            .collect();
        obj.insert("mods".into(), Value::Array(mods));
    }
    if !snapshot.gfvs.is_empty() {
        let gfvs: Vec<Value> = snapshot
            .gfvs
            .iter()
            .map(|g| {
                if let Some(id) = g.target.entity() {
                    entities.insert(id);
                }
                json!({
                    "target": g.target,
                    "ability": g.ability,
                    "key": g.key,
                    "val": round_gfv(g.val),
                })
            })
            .collect();
        obj.insert("gfvs".into(), Value::Array(gfvs));
    }
    Some(Value::Object(obj))
}

#[derive(Default)]
struct FoldedInitial {
    active: Option<u64>,
    mods: HashMap<(u64, u32), ActiveModSnapshot>,
    gfvs: HashMap<(Target, u32, u32), f32>,
}

impl FoldedInitial {
    fn from_snapshot(snapshot: Option<&InitialSnapshot>) -> Self {
        let mut out = Self::default();
        let Some(snapshot) = snapshot else {
            return out;
        };
        out.active = snapshot.active;
        for m in &snapshot.mods {
            out.mods.insert((m.entity_key, m.inst_mod), m.clone());
        }
        for g in &snapshot.gfvs {
            out.gfvs.insert((g.target, g.ability, g.key), g.val);
        }
        out
    }

    fn apply(&mut self, event: &TelemetryEvent) {
        match event {
            TelemetryEvent::Switch { entity } => {
                self.active = Some(*entity);
            }
            TelemetryEvent::Mod {
                act,
                entity_key,
                inst_mod,
                target,
                ability,
                mod_local,
                caster,
            } => match act {
                ModAction::Add => {
                    self.mods.insert(
                        (*entity_key, *inst_mod),
                        ActiveModSnapshot {
                            entity_key: *entity_key,
                            inst_mod: *inst_mod,
                            target: *target,
                            ability: *ability,
                            mod_local: *mod_local,
                            caster: *caster,
                        },
                    );
                }
                ModAction::Del => {
                    self.mods.remove(&(*entity_key, *inst_mod));
                }
            },
            TelemetryEvent::Gfv {
                act,
                target,
                ability,
                key,
                val,
            } => match act {
                GfvAction::Set => {
                    if let Some(val) = *val {
                        self.gfvs.insert((*target, *ability, *key), val);
                    }
                }
                GfvAction::Clr => {
                    self.gfvs.remove(&(*target, *ability, *key));
                }
            },
        }
    }

    fn into_snapshot(self) -> InitialSnapshot {
        let mut mods: Vec<ActiveModSnapshot> = self.mods.into_values().collect();
        mods.sort_by_key(|m| (m.target, m.ability, m.mod_local, m.entity_key, m.inst_mod));
        let mut gfvs: Vec<GfvSnapshot> = self
            .gfvs
            .into_iter()
            .map(|((target, ability, key), val)| GfvSnapshot {
                target,
                ability,
                key,
                val,
            })
            .collect();
        gfvs.sort_by_key(|g| (g.target, g.ability, g.key));
        InitialSnapshot {
            active: self.active,
            mods,
            gfvs,
        }
    }
}

/// The `gi-rotation` format, version 3.
#[derive(Serialize)]
struct Export<'a> {
    format: &'static str,
    version: u32,
    /// What made the file, for a person reading it.
    source: String,
    /// The game version whose traffic it was read as.
    game: &'a str,
    /// The avatar entities of the events, with what tells which characters they are.
    avatars: Vec<AvatarFacts>,
    /// Party builds (characters, weapons, equipped artifacts) resolved at fight time.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    party: Vec<PartyMemberExport>,
    /// Target enemy metadata observed during the fight (when available).
    #[serde(skip_serializing_if = "Option::is_none")]
    enemy: Option<EnemyExport>,
    /// Active avatar, modifiers, and GlobalValues already in effect when the recording begins.
    #[serde(skip_serializing_if = "Option::is_none")]
    initial: Option<Value>,
    /// Casts, hits, switches, modifiers, and GlobalValue updates in chronological order.
    events: Vec<Value>,
}

#[cfg(test)]
mod tests {
    use super::super::events::testing::*;
    use super::super::meter::Summary;
    use super::super::profile::Profile;
    use super::*;

    const ZIBAI: u32 = 10000126;
    const LINNEA: u32 = 10000130;
    const COLUMBINA: u32 = 10000125;
    const SANDRONE: u32 = 10000133;
    const NICOLE: u32 = 10000131;

    const ZIBAI_ENTITY: u32 = 0x0800_0008;
    const LINNEA_ENTITY: u32 = 0x0800_0002;
    const COLUMBINA_ENTITY: u32 = 0x0800_0004;
    const SANDRONE_ENTITY: u32 = 0x0800_0006;
    const NICOLE_ENTITY: u32 = 0x0800_000a;
    const LINNEA_SUMMON: u32 = 0xa030_0412;
    /// Gadget id of Linnea's summon, whose abilities are numbered one later than listed.
    const LINNEA_SUMMON_CONFIG: u32 = 41130001;

    fn recorder() -> Recorder {
        Recorder::new().unwrap()
    }

    fn feed(recorder: &mut Recorder, t: f64, command: (u16, Vec<u8>)) {
        recorder.on_command(command.0, &command.1, t);
    }

    fn hits(recorder: &mut Recorder) -> Vec<Row> {
        recorder
            .rows()
            .iter()
            .filter(|row| row.kind == RowKind::Hit)
            .cloned()
            .collect()
    }

    fn normal(entity: u32) -> HitSpec {
        HitSpec {
            anim_event: Some("ATK01"),
            ..HitSpec::by(entity)
        }
    }

    #[test]
    fn an_ability_hit_is_named_by_the_talent_parameter_behind_it() {
        let mut recorder = recorder();
        feed(
            &mut recorder,
            0.0,
            announce(ZIBAI_ENTITY, 13, "Avatar_Zibai_ElementalArt_Extra"),
        );
        // Batched with another command, as hits arrive.
        let spec = HitSpec {
            damage: 79288.1,
            ability: Some((ZIBAI_ENTITY, 13, 35371)),
            ..HitSpec::by(ZIBAI_ENTITY)
        };
        feed(
            &mut recorder,
            1.5,
            union(&[cast(ZIBAI_ENTITY, 11262), hit(spec)]),
        );

        let rows = hits(&mut recorder);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!((row.avatar, row.character.as_str()), (ZIBAI, "Zibai"));
        assert_eq!(row.what, "Spirit Steed's Stride 1-Hit DMG");
        assert_eq!(row.talents, ["s2.p1"]);
        assert_eq!((row.damage, row.crit, row.element), (79288.1, true, "Geo"));
        assert_eq!(row.unresolved, None);
    }

    #[test]
    fn a_normal_attack_is_named_by_its_animation_event() {
        let mut recorder = recorder();
        feed(&mut recorder, 0.0, cast(ZIBAI_ENTITY, 11261));
        let spec = HitSpec {
            element: 0,
            crit: false,
            ..normal(ZIBAI_ENTITY)
        };
        feed(&mut recorder, 0.2, hit(spec));

        let rows = hits(&mut recorder);
        assert_eq!(rows[0].talents, ["s1.p1"]);
        assert_eq!(
            (rows[0].what.as_str(), rows[0].element, rows[0].crit),
            ("1-Hit DMG", "Physical", false)
        );
    }

    #[test]
    fn a_character_is_known_from_an_announced_ability_before_it_casts() {
        let mut recorder = recorder();
        // The hit comes first: nothing says yet whose entity this is.
        feed(&mut recorder, 0.0, hit(normal(ZIBAI_ENTITY)));
        let rows = hits(&mut recorder);
        assert_eq!((rows[0].avatar, rows[0].character.as_str()), (0, "Unknown"));
        assert!(rows[0].unresolved.is_some());
        // It is counted all the same.
        assert_eq!(rows[0].damage, 1000.0);

        // Learning it afterwards names the earlier hit too.
        feed(
            &mut recorder,
            1.0,
            announce(ZIBAI_ENTITY, 11, "Avatar_Zibai_ElementalArt"),
        );
        let rows = hits(&mut recorder);
        assert_eq!(
            (rows[0].avatar, rows[0].character.as_str()),
            (ZIBAI, "Zibai")
        );
        assert_eq!(rows[0].talents, ["s1.p1"]);
    }

    #[test]
    fn another_characters_ability_on_an_entity_does_not_make_it_that_character() {
        let mut recorder = recorder();
        // Two of Zibai's own, and one a teammate's talent put on her.
        for (instance, ability) in [
            (11, "Avatar_Zibai_ElementalArt"),
            (12, "Avatar_Linnea_ElementalArt"),
            (13, "Avatar_Zibai_ElementalArt_Extra"),
        ] {
            feed(
                &mut recorder,
                0.0,
                announce(ZIBAI_ENTITY, instance, ability),
            );
        }
        feed(&mut recorder, 1.0, hit(normal(ZIBAI_ENTITY)));

        assert_eq!(hits(&mut recorder)[0].avatar, ZIBAI);
    }

    #[test]
    fn a_summon_hit_belongs_to_its_owner_and_finds_its_ability_by_the_hits() {
        let mut recorder = recorder();
        feed(&mut recorder, 0.0, cast(LINNEA_ENTITY, 11302));
        feed(
            &mut recorder,
            0.1,
            gadget(LINNEA_SUMMON, LINNEA_SUMMON_CONFIG, LINNEA_ENTITY),
        );

        // The summon's abilities are numbered one later than its config lists them: number 3
        // is its second listed ability. Only that reading makes both hits attacks.
        for (t, local_id) in [(1.0, 163851), (1.4, 98323)] {
            let spec = HitSpec {
                ability: Some((LINNEA_SUMMON, 3, local_id)),
                ..HitSpec::by(LINNEA_ENTITY)
            };
            feed(&mut recorder, t, hit(spec));
        }
        // A hit the summon itself is the attacker of is its owner's as well.
        let spec = HitSpec {
            ability: Some((LINNEA_SUMMON, 4, 196635)),
            ..HitSpec::by(LINNEA_SUMMON)
        };
        feed(&mut recorder, 2.0, hit(spec));

        let rows = hits(&mut recorder);
        assert_eq!(
            rows.iter().map(|row| row.avatar).collect::<Vec<_>>(),
            [LINNEA; 3]
        );
        assert_eq!(
            rows.iter()
                .map(|row| row.talents.clone())
                .collect::<Vec<_>>(),
            [["s2.p1"], ["s2.p1"], ["s2.p2"]]
        );
    }

    #[test]
    fn team_damage_lists_who_it_is_computed_from() {
        let mut recorder = recorder();
        feed(&mut recorder, 0.0, cast(ZIBAI_ENTITY, 11262));
        feed(&mut recorder, 0.0, cast(COLUMBINA_ENTITY, 11252));
        // The projectile of a Lunar-Crystallize reaction: its one ability deals the hit.
        feed(
            &mut recorder,
            0.5,
            gadget(0xa030_0427, 70950235, 0x4800_0001),
        );
        let spec = HitSpec {
            ability: Some((0xa030_0427, 1, 2097164)),
            contributors: vec![COLUMBINA_ENTITY, ZIBAI_ENTITY],
            ..HitSpec::by(ZIBAI_ENTITY)
        };
        feed(&mut recorder, 1.0, hit(spec));

        let rows = hits(&mut recorder);
        assert_eq!(rows[0].avatar, ZIBAI);
        assert!(rows[0].talents.is_empty());
        assert_eq!(rows[0].tag.as_deref(), Some("MoonCrystallizeWaterDamage"));
        assert_eq!(rows[0].contributors, [COLUMBINA, ZIBAI]);
        assert_eq!(rows[0].what, "Lunar-Crystallize (team)");
    }

    #[test]
    fn a_hit_scaled_by_a_constellation_is_called_by_it() {
        let mut recorder = recorder();
        feed(&mut recorder, 0.0, cast(SANDRONE_ENTITY, 11331));
        feed(
            &mut recorder,
            0.0,
            announce(
                SANDRONE_ENTITY,
                21,
                "Avatar_Marionette_ExtraAttackBullet_Loop",
            ),
        );
        let spec = HitSpec {
            element: 5,
            ability: Some((SANDRONE_ENTITY, 21, 1041)),
            ..HitSpec::by(SANDRONE_ENTITY)
        };
        feed(&mut recorder, 1.0, hit(spec));

        let rows = hits(&mut recorder);
        assert_eq!(rows[0].talents, ["c6.p2"]);
        assert_eq!(rows[0].talents_of, 0);
        assert_eq!(
            rows[0].what,
            "C6 Narcissus Wakes, Her Eyes Upon the Dawn (c6.p2)"
        );
        assert_eq!(rows[0].element, "Cryo");
    }

    #[test]
    fn a_hit_scaled_by_another_characters_talent_says_whose() {
        // Nicole's first constellation makes the active character attack: the hit is that
        // character's, the value that scales it is Nicole's.
        let mut recorder = recorder();
        feed(&mut recorder, 0.0, cast(SANDRONE_ENTITY, 11331));
        feed(
            &mut recorder,
            0.0,
            announce(SANDRONE_ENTITY, 30, "Avatar_Nicole_Constellation_2"),
        );
        let spec = HitSpec {
            element: 5,
            ability: Some((SANDRONE_ENTITY, 30, 35331)),
            ..HitSpec::by(SANDRONE_ENTITY)
        };
        feed(&mut recorder, 1.0, hit(spec));

        let rows = hits(&mut recorder);
        assert_eq!(
            (rows[0].avatar, rows[0].character.as_str()),
            (SANDRONE, "Sandrone")
        );
        assert_eq!(rows[0].talents, ["c1.p1"]);
        assert_eq!(rows[0].talents_of, NICOLE);
        assert_eq!(
            rows[0].what,
            "Nicole: C1 \"Do Not Be Afraid, Child Who Is Loved\" (c1.p1)"
        );
    }

    #[test]
    fn a_reaction_is_the_hit_of_whoever_triggered_it() {
        // Overloaded, as recorded in 7.2: the ability is one of an entity that only deals
        // reactions and announces nothing, the attacker is the character.
        let mut recorder = recorder();
        feed(&mut recorder, 0.0, cast(NICOLE_ENTITY, 11312));
        let spec = HitSpec {
            element: 1,
            crit: false,
            ability: Some((0x9810_0001, 14, 65539)),
            ..HitSpec::by(NICOLE_ENTITY)
        };
        feed(&mut recorder, 0.2, hit(spec));

        let rows = hits(&mut recorder);
        assert_eq!(
            (rows[0].avatar, rows[0].character.as_str()),
            (NICOLE, "Nicole")
        );
        assert_eq!(rows[0].what, "Overloaded");
        assert_eq!(rows[0].tag.as_deref(), Some("ExplodeDamage"));
        assert!(rows[0].talents.is_empty());
        assert_eq!(
            (rows[0].element, rows[0].unresolved.as_deref()),
            ("Pyro", None)
        );
    }

    #[test]
    fn what_the_ground_does_is_nobodys_hit() {
        // The shock of electrified water, as recorded in 7.2: dealt by the level entity.
        const LEVEL: u32 = 0x5800_010c;
        let mut recorder = recorder();
        let spec = HitSpec {
            element: 4,
            crit: false,
            ability: Some((LEVEL, 1, 10)),
            ..HitSpec::by(LEVEL)
        };
        feed(&mut recorder, 0.0, hit(spec));

        let rows = hits(&mut recorder);
        assert_eq!(
            (rows[0].avatar, rows[0].character.as_str()),
            (0, "Environment")
        );
        assert_eq!(rows[0].what, "Electro-Charged");
        assert_eq!(rows[0].tag.as_deref(), Some("ShockDamage"));
        assert_eq!(rows[0].unresolved, None);
    }

    #[test]
    fn hits_that_share_a_tag_are_told_apart_by_their_further_tags() {
        const VESNA: u32 = 10000143;
        const VESNA_ENTITY: u32 = 0x0800_000c;
        const TEAM: u32 = 0x4800_0001;
        /// Gadget id of a Stellar Swirl vortex, whose one ability bursts once or twice.
        const VORTEX: u32 = 70950237;

        let mut recorder = recorder();
        feed(&mut recorder, 0.0, cast(VESNA_ENTITY, 11432));
        feed(
            &mut recorder,
            0.0,
            announce(VESNA_ENTITY, 9, "Avatar_Girl_Sword_Vesna_AniEvent_Attack"),
        );
        // Her sword's Stellar Swirl hit: the attack states 100%, its further tag is what a
        // talent parameter is given to.
        let spec = HitSpec {
            element: 7,
            ability: Some((VESNA_ENTITY, 9, 33059)),
            ..HitSpec::by(VESNA_ENTITY)
        };
        feed(&mut recorder, 1.0, hit(spec));
        // The second burst of a vortex, which the whole team deals.
        feed(&mut recorder, 1.5, gadget(0xa030_0500, VORTEX, TEAM));
        let spec = HitSpec {
            element: 5,
            ability: Some((0xa030_0500, 1, 360467)),
            contributors: vec![VESNA_ENTITY],
            ..HitSpec::by(VESNA_ENTITY)
        };
        feed(&mut recorder, 2.0, hit(spec));

        let rows = hits(&mut recorder);
        assert_eq!(rows[0].talents, ["s2.p7", "a1.p3"]);
        assert_eq!(
            rows[0].what,
            "Windborne Sword Lv. 3 Spirit Blade Stellar Swirl DMG"
        );
        assert_eq!(rows[0].tags, ["Vesna_Elemental_Art_C_Sword_Star"]);

        assert!(rows[1].talents.is_empty());
        assert_eq!(rows[1].tag.as_deref(), Some("StarSwirlIceDamage"));
        assert_eq!(rows[1].tags, ["StarSwirl_Ice_Burst_02"]);
        assert_eq!(rows[1].what, "Stellar Swirl vortex (level 2) (team)");
        assert_eq!(rows[1].contributors, [VESNA]);
    }

    #[test]
    fn a_normal_attack_of_an_older_character_is_named_by_what_it_gives_the_attacks_tag() {
        const KAEYA: u32 = 10000015;
        const KAEYA_ENTITY: u32 = 0x0800_000e;
        let mut recorder = recorder();
        feed(&mut recorder, 0.0, cast(KAEYA_ENTITY, 10073));
        feed(&mut recorder, 0.5, hit(normal(KAEYA_ENTITY)));

        let rows = hits(&mut recorder);
        assert_eq!(
            (rows[0].avatar, rows[0].character.as_str()),
            (KAEYA, "Kaeya")
        );
        assert_eq!(rows[0].talents, ["s1.p1"]);
        assert_eq!(rows[0].what, "1-Hit DMG");
        assert_eq!(rows[0].talents_of, 0);
    }

    #[test]
    fn a_hit_the_table_does_not_know_is_still_counted_under_the_best_name_there_is() {
        let mut recorder = recorder();
        feed(&mut recorder, 0.0, cast(ZIBAI_ENTITY, 11262));
        // An ability nothing is known of.
        let spec = HitSpec {
            damage: 300.0,
            ability: Some((ZIBAI_ENTITY, 99, 7)),
            ..HitSpec::by(ZIBAI_ENTITY)
        };
        feed(&mut recorder, 1.0, hit(spec));
        feed(&mut recorder, 2.0, hit(normal(ZIBAI_ENTITY)));

        let rows = hits(&mut recorder);
        assert_eq!(rows[0].what, "Unknown hit");
        assert_eq!(
            rows[0].unresolved.as_deref(),
            Some("entity kind 1 ability 99 /7")
        );

        let summary = Summary::of(recorder.rows());
        assert_eq!((summary.hits, summary.damage), (2, 1300.0));
        assert_eq!(summary.characters[0].character, "Zibai");
        assert_eq!(summary.characters[0].skills.len(), 2);
    }

    #[test]
    fn while_paused_nothing_is_kept_but_entities_are_still_followed() {
        let mut recorder = recorder();
        recorder.set_recording(false);
        feed(&mut recorder, 0.0, cast(ZIBAI_ENTITY, 11261));
        feed(&mut recorder, 0.5, hit(normal(ZIBAI_ENTITY)));
        assert!(recorder.rows().is_empty());

        recorder.set_recording(true);
        feed(&mut recorder, 1.0, hit(normal(ZIBAI_ENTITY)));
        let rows = recorder.rows().to_vec();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].character, "Zibai");
    }

    #[test]
    fn a_new_connection_keeps_what_was_recorded_as_it_was() {
        let mut recorder = recorder();
        feed(&mut recorder, 0.0, cast(ZIBAI_ENTITY, 11261));
        feed(&mut recorder, 0.5, hit(normal(ZIBAI_ENTITY)));

        recorder.new_connection();
        // The same entity id is another character's now.
        feed(&mut recorder, 10.0, cast(ZIBAI_ENTITY, 11301));
        feed(&mut recorder, 10.5, hit(normal(ZIBAI_ENTITY)));

        let rows = hits(&mut recorder);
        assert_eq!(
            rows.iter().map(|row| row.avatar).collect::<Vec<_>>(),
            [ZIBAI, LINNEA]
        );

        // And a recording tells the two apart.
        let export: Value = serde_json::from_str(&recorder.export()).unwrap();
        let avatars = export["avatars"].as_array().unwrap();
        assert_eq!(avatars.len(), 2);
        assert_ne!(avatars[0]["entity"], avatars[1]["entity"]);
        assert_eq!(avatars[0]["skills"], json!([11261]));
        assert_eq!(avatars[1]["skills"], json!([11301]));
        assert_eq!(export["events"][1]["attacker"], avatars[0]["entity"]);
        assert_eq!(export["events"][3]["attacker"], avatars[1]["entity"]);

        recorder.clear();
        assert!(recorder.rows().is_empty());
    }

    #[test]
    fn a_recording_says_only_what_the_game_said() {
        let mut recorder = recorder();
        feed(&mut recorder, 5.0, cast(ZIBAI_ENTITY, 11262));
        feed(
            &mut recorder,
            5.0,
            announce(ZIBAI_ENTITY, 13, "Avatar_Zibai_ElementalArt_Extra"),
        );
        let spec = HitSpec {
            damage: 79288.12,
            ability: Some((ZIBAI_ENTITY, 13, 35371)),
            ..HitSpec::by(ZIBAI_ENTITY)
        };
        feed(&mut recorder, 6.25, hit(spec));
        // A summon's hit, the team's, and one nothing explains: all of them are in it.
        feed(
            &mut recorder,
            6.5,
            gadget(LINNEA_SUMMON, LINNEA_SUMMON_CONFIG, ZIBAI_ENTITY),
        );
        let spec = HitSpec {
            crit: false,
            ability: Some((LINNEA_SUMMON, 3, 163851)),
            contributors: vec![ZIBAI_ENTITY],
            ..HitSpec::by(LINNEA_SUMMON)
        };
        feed(&mut recorder, 7.0, hit(spec));
        feed(&mut recorder, 8.0, hit(HitSpec::by(ZIBAI_ENTITY)));

        // The summon is Linnea's kind, so the meter calls its hit by her talent.
        let summoned = hits(&mut recorder)[1].what.clone();
        assert!(summoned.starts_with("Linnea: ") && summoned.ends_with(" (team)"));

        let export: Value = serde_json::from_str(&recorder.export()).unwrap();
        assert_eq!(export["format"], "gi-rotation");
        assert_eq!(export["version"], 3);
        assert!(export.get("initial").is_none());
        assert_eq!(export["game"], "7.3");
        let entity = u64::from(ZIBAI_ENTITY);
        assert_eq!(
            export["avatars"],
            json!([{"entity": entity, "skills": [11262],
                    "abilities": [name_hash("Avatar_Zibai_ElementalArt_Extra")]}])
        );
        assert_eq!(
            export["events"],
            json!([
                {"type": "cast", "t": 0.0, "entity": entity, "skill": 11262, "who": "Zibai"},
                {"type": "hit", "t": 1.25, "attacker": entity, "damage": 79288.1, "crit": true,
                 "element": "Geo", "ability": name_hash("Avatar_Zibai_ElementalArt_Extra"),
                 "local": 35371, "who": "Zibai", "what": "Spirit Steed's Stride 1-Hit DMG"},
                {"type": "hit", "t": 2.0, "attacker": entity, "damage": 1000.0, "crit": false,
                 "element": "Geo", "gadget": LINNEA_SUMMON_CONFIG, "instance": 3, "local": 163851,
                 "contributors": [entity], "who": "Zibai", "what": summoned},
                {"type": "hit", "t": 3.0, "attacker": entity, "damage": 1000.0, "crit": true,
                 "element": "Geo", "who": "Zibai", "what": "Unknown hit"},
            ])
        );
    }

    #[test]
    fn newer_game_data_names_the_current_fight_again() {
        let mut recorder = recorder();
        feed(&mut recorder, 0.0, cast(ZIBAI_ENTITY, 11261));
        feed(&mut recorder, 1.0, hit(normal(ZIBAI_ENTITY)));
        assert_eq!(hits(&mut recorder)[0].what, "1-Hit DMG");

        // A table that knows nothing: the hit keeps its number and loses its name.
        let empty =
            r#"{"revision": "none", "avatars": {}, "skills": {}, "abilities": {}, "gadgets": {}}"#;
        recorder.set_data(Data {
            serial: 99,
            profile: Profile::load().unwrap(),
            table: HitTable::from_json(empty).unwrap(),
        });
        let rows = hits(&mut recorder);
        assert_eq!(
            (rows[0].what.as_str(), rows[0].damage),
            ("Unknown hit", 1000.0)
        );
        assert_eq!(recorder.data_serial(), 99);
    }

    #[test]
    fn left_recording_the_oldest_events_go() {
        let mut recorder = recorder();
        for index in 0..=MAX_EVENTS {
            let event = Event::Cast {
                entity: ZIBAI_ENTITY,
                skill: 11261,
            };
            recorder.keep(index as f64, event);
            // Rows are made as the window draws: some before the oldest go, some after.
            if index % 30_000 == 0 {
                recorder.rows();
            }
        }

        let dropped = MAX_EVENTS / 10;
        let rows = recorder.rows();
        assert_eq!(rows.len(), MAX_EVENTS - dropped + 1);
        assert_eq!(rows[0].t, dropped as f64);
        assert_eq!(rows[rows.len() - 1].t, MAX_EVENTS as f64);
    }

    #[test]
    fn a_hit_reaction_is_kept_on_the_row_and_in_the_recording() {
        use super::super::events::HitReaction;

        let mut recorder = recorder();
        feed(&mut recorder, 0.0, cast(NICOLE_ENTITY, 11311));
        for (t, element, reaction) in [
            (1.0, 5, 7),
            (2.0, 1, 2),
            (3.0, 4, 34),
            (4.0, 3, 35),
            (5.0, 1, 0),
        ] {
            feed(
                &mut recorder,
                t,
                hit(HitSpec {
                    element,
                    reaction,
                    ..normal(NICOLE_ENTITY)
                }),
            );
        }

        let rows = hits(&mut recorder);
        assert_eq!(
            rows.iter().map(|row| row.reaction).collect::<Vec<_>>(),
            [
                Some(HitReaction::Melt),
                Some(HitReaction::Vaporize),
                Some(HitReaction::Aggravate),
                Some(HitReaction::Spread),
                None,
            ]
        );

        let export: Value = serde_json::from_str(&recorder.export()).unwrap();
        let exported_hits: Vec<_> = export["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["type"] == "hit")
            .collect();
        assert_eq!(exported_hits[0]["reaction"], "melt");
        assert_eq!(exported_hits[1]["reaction"], "vaporize");
        assert_eq!(exported_hits[2]["reaction"], "aggravate");
        assert_eq!(exported_hits[3]["reaction"], "spread");
        assert!(exported_hits[4].get("reaction").is_none());
    }

    #[test]
    fn abilities_synced_from_the_server_name_hits_without_client_announcements() {
        let mut recorder = recorder();
        let (cmd, body) = team_update(&[(
            NICOLE_ENTITY,
            &[(18, "Avatar_Nicole_Attack01")],
            &[(37, "Avatar_Nicole_Constellation_2")],
        )]);
        recorder.on_server_command(cmd, &body, 0.0);
        let (cmd, body) = entity_appear(NICOLE_ENTITY, &[(19, "Avatar_Nicole_Attack02")]);
        recorder.on_server_command(cmd, &body, 0.0);

        for (t, instance, local) in [(1.0, 18, 529), (2.0, 37, 35331), (3.0, 19, 529)] {
            feed(
                &mut recorder,
                t,
                hit(HitSpec {
                    element: 1,
                    ability: Some((NICOLE_ENTITY, instance, local)),
                    ..HitSpec::by(NICOLE_ENTITY)
                }),
            );
        }

        let rows = hits(&mut recorder);
        assert_eq!(
            rows.iter()
                .map(|row| (row.avatar, row.talents.clone(), row.unresolved.is_none()))
                .collect::<Vec<_>>(),
            [
                (NICOLE, vec!["s1.p1".to_owned()], true),
                (NICOLE, vec!["c1.p1".to_owned()], true),
                (NICOLE, vec!["s1.p2".to_owned()], true),
            ]
        );
    }

    #[test]
    fn v3_telemetry_exports_initial_snapshot_and_chronological_events_without_affecting_meter() {
        const TEAM: u32 = 0x4800_0001;
        let mut recorder = recorder();

        // While paused, pre-fight setup happens: Nicole is on field and activates Guidance + Team buff.
        recorder.set_recording(false);
        feed(
            &mut recorder,
            0.0,
            announce(NICOLE_ENTITY, 10, "Avatar_Nicole_ElementalArt"),
        );
        feed(
            &mut recorder,
            0.0,
            announce(SANDRONE_ENTITY, 11, "Avatar_MarionetteNew_ElementalArt"),
        );
        feed(&mut recorder, 0.0, announce(TEAM, 2, "Relic_6.6_Nicole"));
        feed(&mut recorder, 0.5, animator_state(NICOLE_ENTITY));
        feed(
            &mut recorder,
            1.0,
            mod_add(NICOLE_ENTITY, 1, 10, 15, None, None),
        );
        // A transient modifier that expires before recording starts must not remain in `initial`.
        feed(
            &mut recorder,
            1.1,
            mod_add(NICOLE_ENTITY, 2, 10, 14, None, None),
        );
        feed(&mut recorder, 1.2, mod_del(NICOLE_ENTITY, 2));
        feed(
            &mut recorder,
            1.5,
            gfv_set(NICOLE_ENTITY, 0, 3499109537, 4.0),
        );

        // Start recording: captures pre-fight snapshot, then records switch, mods, cast, and hit.
        recorder.set_recording(true);
        // Team mod added after recording starts but before first cast folds into `initial`.
        feed(
            &mut recorder,
            4.0,
            mod_add(TEAM, 5, 2, 18, Some(NICOLE_ENTITY), None),
        );
        // Switch + union(mod_add + cast + hit) at t=5.0 preserve exact wire order!
        let (cmd, body) = entity_switch(SANDRONE_ENTITY, 3);
        recorder.on_server_command(cmd, &body, 5.0);
        feed(
            &mut recorder,
            5.0,
            union(&[
                mod_add(SANDRONE_ENTITY, 3, 11, 1, None, None),
                cast(SANDRONE_ENTITY, 11332),
                hit(HitSpec {
                    element: 5,
                    ..normal(SANDRONE_ENTITY)
                }),
            ]),
        );
        feed(&mut recorder, 6.0, mod_del(NICOLE_ENTITY, 1));
        feed(&mut recorder, 6.5, gfv_clear(NICOLE_ENTITY, 3499109537));

        // Meter rows still contain ONLY casts and hits (unaffected by telemetry).
        let rows = recorder.rows().to_vec();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, RowKind::Cast);
        assert_eq!(rows[1].kind, RowKind::Hit);

        let export: Value = serde_json::from_str(&recorder.export()).unwrap();
        assert_eq!(export["version"], 3);

        // Both Nicole (buff-only) and Sandrone are exported in `avatars`.
        let avatar_entities: Vec<u64> = export["avatars"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["entity"].as_u64().unwrap())
            .collect();
        assert!(avatar_entities.contains(&u64::from(NICOLE_ENTITY)));
        assert!(avatar_entities.contains(&u64::from(SANDRONE_ENTITY)));

        // `initial` has Nicole active, Nicole's active mod #15 + Team mod #18 (not the expired #14), and GFV 4.0.
        assert_eq!(export["initial"]["active"], u64::from(NICOLE_ENTITY));
        assert_eq!(
            export["initial"]["mods"],
            json!([
                {
                    "target": u64::from(NICOLE_ENTITY),
                    "ability": name_hash("Avatar_Nicole_ElementalArt"),
                    "mod": 15,
                },
                {
                    "target": "team",
                    "ability": name_hash("Relic_6.6_Nicole"),
                    "mod": 18,
                    "caster": u64::from(NICOLE_ENTITY),
                }
            ])
        );
        assert_eq!(
            export["initial"]["gfvs"],
            json!([
                {
                    "target": u64::from(NICOLE_ENTITY),
                    "ability": 0,
                    "key": 3499109537u64,
                    "val": 4.0,
                }
            ])
        );

        // Timeline events start at t=0.0 (first cast/hit = 5.0) in exact wire order.
        let types: Vec<(&str, f64)> = export["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|ev| (ev["type"].as_str().unwrap(), ev["t"].as_f64().unwrap()))
            .collect();
        assert_eq!(
            types,
            [
                ("switch", 0.0),
                ("mod", 0.0),
                ("cast", 0.0),
                ("hit", 0.0),
                ("mod", 1.0),
                ("gfv", 1.5),
            ]
        );
        assert_eq!(export["events"][0]["entity"], u64::from(SANDRONE_ENTITY));
        assert_eq!(export["events"][1]["act"], "add");
        assert_eq!(export["events"][1]["mod"], 1);
        assert_eq!(export["events"][4]["act"], "del");
        assert_eq!(export["events"][4]["mod"], 15);
        assert_eq!(export["events"][5]["act"], "clr");
        assert!(export["events"][5].get("val").is_none());
    }

    #[test]
    fn exports_party_builds_with_live_swaps_and_enemy_level_across_clear() {
        use super::super::builds::{ExportArtifact, SkillSlot, StoredAvatar, WeaponBuild};
        use super::super::wire::build::{bytes, varint, varint_bytes};
        use crate::good::{Substat, TalentLevel};

        let mut recorder = recorder();

        // Populate PlayerBuilds as if PlayerStoreNotify + AvatarDataNotify arrived at login.
        let mut builds = PlayerBuilds::default();
        let make_art = |item_id: u32, set: &str| ExportArtifact {
            set_key: set.to_string(),
            slot_key: "flower".to_string(),
            level: 20,
            rarity: 5,
            main_stat_key: "hp".to_string(),
            lock: true,
            substats: vec![Substat {
                key: "critRate_".to_string(),
                value: 10.5,
                initial_value: 3.5,
            }],
            total_rolls: 9,
            astral_mark: false,
            elixir_crafted: false,
            unactivated_substats: Vec::new(),
            item_id,
        };
        builds
            .artifacts_by_guid
            .insert(9001, make_art(46543, "LoginFlower"));
        builds
            .artifacts_by_guid
            .insert(9002, make_art(48543, "SwappedFlower"));
        builds.weapons_by_guid.insert(
            8001,
            WeaponBuild {
                id: 11501,
                level: 90,
                ascension: 6,
                refinement: 1,
            },
        );
        builds.skill_types.insert(11261, SkillSlot::Auto);
        builds.skill_types.insert(11262, SkillSlot::Skill);
        builds.skill_types.insert(11265, SkillSlot::Burst);
        builds.avatars.insert(
            ZIBAI,
            StoredAvatar {
                depot: 12601,
                level: 90,
                ascension: 6,
                constellation: 2,
                talent: TalentLevel {
                    auto: 1,
                    skill: 8,
                    burst: 8,
                },
                equip_guids: vec![8001, 9001],
                is_trial: false,
            },
        );
        recorder.set_player_builds(builds);

        // Build a SceneTeamUpdateNotify (6295) carrying SceneEntityInfo -> SceneAvatarInfo
        // with a mid-session swapped artifact (9002) and R5 weapon (11511), plus talent lv 10.
        let prop_4001 = |lv: u32| {
            let prop_val = [varint(1, 4001), varint(2, lv.into()), varint(4, lv.into())].concat();
            bytes(5, &[varint(1, 4001), bytes(2, &prop_val)].concat())
        };
        let weapon_msg = [
            varint(3, 11511),
            varint(4, 8002),
            varint(5, 90),
            varint(6, 6),
            bytes(8, &[varint(1, 111511), varint(2, 4)].concat()),
        ]
        .concat();
        let reliquary_msg = [varint(1, 48543), varint(2, 9002), varint(3, 21)].concat();
        let talents_packed: Vec<u8> = [1261u64, 1262, 1263, 1264, 1265, 1266]
            .into_iter()
            .flat_map(varint_bytes)
            .collect();
        let scene_avatar = [
            varint(1, 759325459),
            varint(2, ZIBAI.into()),
            varint(6, 12601),
            bytes(7, &talents_packed),
            bytes(8, &weapon_msg),
            bytes(9, &reliquary_msg),
            bytes(13, &[varint(1, 11262), varint(2, 10)].concat()),
        ]
        .concat();
        let entity_info = [
            varint(1, 1),
            varint(2, ZIBAI_ENTITY.into()),
            prop_4001(95),
            bytes(10, &scene_avatar),
        ]
        .concat();
        let team_avatar = [
            varint(1, ZIBAI_ENTITY.into()),
            bytes(5, &entity_info),
            varint(2, 1),
        ]
        .concat();
        recorder.on_server_command(6295, &bytes(10, &team_avatar), 0.1);

        // Monster appears via 23648 with level 103.
        let monster_info = [
            varint(1, 2),
            varint(2, MONSTER.into()),
            prop_4001(103),
        ]
        .concat();
        recorder.on_server_command(23648, &bytes(7, &monster_info), 0.2);

        // Reset tracker (simulating recording a second fight in the same session).
        recorder.clear();

        feed(&mut recorder, 1.0, cast(ZIBAI_ENTITY, 11262));
        feed(
            &mut recorder,
            1.5,
            hit(HitSpec {
                damage: 50000.0,
                crit: true,
                element: 8,
                anim_event: Some("ATK01"),
                ..HitSpec::by(ZIBAI_ENTITY)
            }),
        );

        let export: Value = serde_json::from_str(&recorder.export()).unwrap();
        assert_eq!(export["enemy"], json!({"level": 103}));
        assert_eq!(export["party"].as_array().unwrap().len(), 1);
        let member = &export["party"][0];
        assert_eq!(member["avatar"], ZIBAI);
        assert_eq!(member["depot"], 12601);
        assert_eq!(member["level"], 95);
        assert_eq!(member["ascension"], 6);
        assert_eq!(member["constellation"], 6);
        assert_eq!(member["talent"], json!({"auto": 1, "skill": 10, "burst": 8}));
        assert_eq!(
            member["weapon"],
            json!({"id": 11511, "level": 90, "ascension": 6, "refinement": 5})
        );
        assert_eq!(member["artifacts"].as_array().unwrap().len(), 1);
        assert_eq!(member["artifacts"][0]["setKey"], "SwappedFlower");
        assert_eq!(member["artifacts"][0]["itemId"], 48543);
    }
}
