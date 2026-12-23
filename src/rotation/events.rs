//! What the game's traffic says of a fight, before anything is looked up in game data.
//!
//! The client decides hits and reports each one to the server, so everything here is read from
//! client to server traffic: skill casts, the summons and projectiles the client creates, the
//! abilities its entities announce, and the hits themselves with the damage shown on screen.
//!
//! Nothing here knows what a hit is called or which talent scales it: that takes game data,
//! which can be wrong or behind. A recording is made of these events alone, so whatever reads
//! one can be corrected afterwards and read it again.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde::Serialize;

use super::builds::{EquipChange, LiveAvatar, WeaponBuild};
use super::profile::Profile;
use super::wire::Message;

/// The game's element ids, by the names players know them by.
pub const ELEMENTS: [&str; 9] = [
    "Physical", "Pyro", "Hydro", "Dendro", "Electro", "Cryo", "Frozen", "Anemo", "Geo",
];

pub const ENTITY_AVATAR: u32 = 1;
const ENTITY_MONSTER: u32 = 2;
/// The entity the client keeps the reactions of elements on (0x98100001 in 7.2).
const ENTITY_ELEMENTS: u32 = 3;
/// The party-wide team entity (0x48... in 7.2) that hosts team buffs and resonance modifiers.
const ENTITY_TEAM: u32 = 9;
const ENTITY_LEVEL: u32 = 11;

/// An entity id carries its type in bits 27 to 30; bit 31 marks entities the client created.
pub fn entity_type(entity: u32) -> u32 {
    (entity >> 27) & 0xf
}

/// One of the entities a scene has itself. They announce no abilities: an ability of theirs
/// is known by its number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scene {
    /// Deals the reactions of elements: Overloaded, Swirl and the like.
    Elements,
    /// Deals what the ground does: burning grass, electrified water.
    Level,
}

/// An elemental reaction that modifies this hit's own damage (not a separate reaction hit).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HitReaction {
    Melt,
    Vaporize,
    Aggravate,
    Spread,
}

impl HitReaction {
    /// From the game's `ElementReactionType` on an `AttackResult`.
    pub fn from_game(code: u32) -> Option<Self> {
        match code {
            2 => Some(Self::Vaporize),
            7 => Some(Self::Melt),
            34 => Some(Self::Aggravate),
            35 => Some(Self::Spread),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Melt => "Melt",
            Self::Vaporize => "Vaporize",
            Self::Aggravate => "Aggravate",
            Self::Spread => "Spread",
        }
    }
}

/// What made a hit, as far as the traffic alone says. Every variant has its own field names,
/// and in a recording they are the hit's own fields.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Origin {
    /// An action of an ability its entity announced: the hash of the ability's name and the
    /// action's position in the ability.
    Ability { ability: u32, local: u32 },
    /// An action of an ability of a summon or projectile, which announces none: the gadget's
    /// id, the ability's number on the gadget and the action's position.
    Gadget {
        gadget: u32,
        instance: u32,
        local: u32,
    },
    /// The same of one of the scene's own entities.
    Scene {
        scene: Scene,
        instance: u32,
        local: u32,
    },
    /// A normal, charged or plunging attack: the hash of its animation event's name.
    Anim { anim: u32 },
    /// An ability of an entity of a kind nothing is known of, by the number of the kind.
    Other {
        caster: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        caster_entity: Option<u64>,
        instance: u32,
        local: u32,
    },
}

impl Origin {
    /// For a person looking into a hit that nothing explains.
    pub fn describe(&self) -> String {
        match *self {
            Origin::Ability { ability, local } => format!("ability #{ability:08x} /{local}"),
            Origin::Gadget {
                gadget,
                instance,
                local,
            } => format!("gadget {gadget} ability {instance} /{local}"),
            Origin::Scene {
                scene,
                instance,
                local,
            } => format!("{scene:?} ability {instance} /{local}").to_lowercase(),
            Origin::Anim { anim } => format!("animation event #{anim:08x}"),
            Origin::Other {
                caster,
                instance,
                local,
                ..
            } => format!("entity kind {caster} ability {instance} /{local}"),
        }
    }
}

/// What a hit says made it, in the terms of its connection.
#[derive(Clone, Debug, PartialEq)]
enum Source {
    /// The entity whose ability it is, the ability's number on it, the action's position.
    Ability {
        caster: u32,
        instance: u32,
        local: u32,
    },
    AnimEvent(u32),
    Unknown,
}

#[derive(Clone, Debug)]
pub struct Hit {
    attacker: u32,
    target: u32,
    pub damage: f32,
    pub crit: bool,
    /// The game's element id; see `ELEMENTS`.
    pub element: u32,
    /// Amplifying or additive reaction that modified this hit (Melt, Vaporize, Aggravate, Spread).
    pub reaction: Option<HitReaction>,
    source: Source,
    contributors: Vec<u32>,
}

impl Hit {
    pub fn element_name(&self) -> &'static str {
        ELEMENTS.get(self.element as usize).copied().unwrap_or("?")
    }
}

#[derive(Clone, Debug)]
pub enum Event {
    /// A character used a skill.
    Cast {
        entity: u32,
        skill: u32,
    },
    Hit(Hit),
}

/// Who a modifier or GlobalFloatValue belongs to in a v3 recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Target {
    Entity(u64),
    Team,
    Monster,
    /// The scene's elements entity, carrying its one-based ability instance.
    Elements(u32),
}

impl Target {
    pub fn entity(self) -> Option<u64> {
        match self {
            Self::Entity(id) => Some(id),
            Self::Team | Self::Monster | Self::Elements(_) => None,
        }
    }
}

impl Serialize for Target {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match *self {
            Self::Entity(id) => serializer.serialize_u64(id),
            Self::Team => serializer.serialize_str("team"),
            Self::Monster => serializer.serialize_str("monster"),
            Self::Elements(_) => serializer.serialize_str("elements"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ModAction {
    Add,
    Del,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GfvAction {
    Set,
    Clr,
}

/// State-change telemetry emitted alongside casts and hits for v3 recordings.
#[derive(Clone, Debug, PartialEq)]
pub enum TelemetryEvent {
    Switch {
        entity: u64,
    },
    /// An application or reaction is an observation, not necessarily a persistent aura.
    Element {
        target: u64,
        source: Option<u64>,
        incoming: u32,
        existing: Option<u32>,
        reaction: Option<u32>,
    },
    Mod {
        act: ModAction,
        /// Session-unique raw entity id, used internally to pair add/del when folding pre-fight state.
        entity_key: u64,
        inst_mod: u32,
        target: Target,
        ability: u32,
        mod_local: u32,
        caster: Option<Target>,
    },
    Gfv {
        act: GfvAction,
        target: Target,
        ability: u32,
        key: u32,
        val: Option<f32>,
    },
}

/// One item read from a client command, preserving wire order across hits, casts, and telemetry.
#[derive(Clone, Debug)]
pub enum Tracked {
    Event(Event),
    Telemetry(TelemetryEvent),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ActiveModSnapshot {
    pub entity_key: u64,
    pub inst_mod: u32,
    pub target: Target,
    pub ability: u32,
    pub mod_local: u32,
    pub caster: Option<Target>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GfvSnapshot {
    pub target: Target,
    pub ability: u32,
    pub key: u32,
    pub val: f32,
}

/// Pre-recording state of the current connection: active avatar, active modifiers, and GlobalValues.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InitialSnapshot {
    pub active: Option<u64>,
    pub mods: Vec<ActiveModSnapshot>,
    pub gfvs: Vec<GfvSnapshot>,
}

#[derive(Clone, Debug)]
struct ActiveMod {
    target: Target,
    ability: u32,
    mod_local: u32,
    caster: Option<Target>,
}

/// An event's entities and origin, worked out with what its connection has said so far.
/// Entity ids here are unique in the recording: a connection's ids start over with the next.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    /// Who cast or hit: for a hit, the entity at the end of the chain of whatever created the
    /// attacker, normally a character.
    pub who: u64,
    /// The target entity for a hit (normally a monster); 0 for casts.
    pub target: u64,
    pub origin: Option<Origin>,
    /// For damage a team deals together: the entities it is computed from.
    pub contributors: Vec<u64>,
}

/// What an avatar entity said of itself: enough to tell which character it is.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AvatarFacts {
    pub entity: u64,
    /// The skills it cast. A skill belongs to one character.
    pub skills: Vec<u32>,
    /// The hashes of the names of the abilities it announced. Some belong to one character.
    pub abilities: Vec<u32>,
}

/// Follows the client's combat commands of one connection at a time.
pub struct Tracker {
    profile: Profile,
    /// Connection prefix, plus fresh prefixes for avatar slots reused within it.
    session: u32,
    generation: u32,
    avatar_generations: HashMap<u32, u32>,
    /// Summon or projectile entity -> (gadget id, the entity that created it).
    gadgets: HashMap<u32, (u32, u32)>,
    /// (entity, ability number) -> hash of the ability's name, as the entity announced it.
    abilities: HashMap<(u32, u32), u32>,
    /// Entity -> the skills it cast.
    skills: HashMap<u32, BTreeSet<u32>>,
    /// Gadget id -> the (ability number, position) pairs its hits named. Not every gadget
    /// numbers its abilities from 1, and nothing but its hits says from what.
    gadget_hits: HashMap<u32, HashSet<(u32, u32)>>,
    /// Current on-field avatar entity id in this connection.
    active_avatar: Option<u32>,
    /// (target entity, instanced modifier id) -> active modifier facts, so a remove invoke
    /// knows which ability and local index ended.
    active_mods: HashMap<(u32, u32), ActiveMod>,
    /// (owner entity, ability hash, key hash) -> last GlobalFloatValue seen, to skip repeats.
    gfv_state: HashMap<(u32, u32, u32), f32>,
    /// Live avatar state from `SceneTeamUpdateNotify` (`1144`) and `SceneEntityAppearNotify` (`4469`).
    live_avatars: HashMap<u32, LiveAvatar>,
    /// Party avatar entity ids in the order reported by the latest `SceneTeamUpdateNotify`.
    scene_team: Vec<u32>,
    /// Monster entity id -> level (prop 4001) reported by `SceneEntityAppearNotify`.
    monster_levels: HashMap<u32, u32>,
    /// Live equipment swaps observed in `AvatarEquipChangeNotify` (`5724`), drained by `Recorder`.
    pending_equip_changes: Vec<EquipChange>,
    /// Grows whenever something is learned that changes what earlier events come to.
    revision: u64,
}

impl Tracker {
    pub fn new(profile: Profile) -> Self {
        Self {
            profile,
            session: 0,
            generation: 0,
            avatar_generations: HashMap::new(),
            gadgets: HashMap::new(),
            abilities: HashMap::new(),
            skills: HashMap::new(),
            gadget_hits: HashMap::new(),
            active_avatar: None,
            active_mods: HashMap::new(),
            gfv_state: HashMap::new(),
            live_avatars: HashMap::new(),
            scene_team: Vec::new(),
            monster_levels: HashMap::new(),
            pending_equip_changes: Vec::new(),
            revision: 0,
        }
    }

    /// The game version the profile was made for.
    pub fn game_version(&self) -> &str {
        &self.profile.game
    }

    pub fn set_profile(&mut self, profile: Profile) {
        self.profile = profile;
    }

    pub fn records_auras(&self) -> bool {
        let invoke = &self.profile.ability_invoke;
        invoke.mod_change != 0
            && invoke.mod_action != 0
            && invoke.head != 0
            && invoke.head_caster != 0
            && invoke.head_inst_mod != 0
            && (invoke.mod_parent != 0 || invoke.head_inst_ab != 0)
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn gadget_hits(&self) -> &HashMap<u32, HashSet<(u32, u32)>> {
        &self.gadget_hits
    }

    /// The game connected anew: its entity ids start over.
    pub fn new_connection(&mut self) {
        self.generation += 1;
        self.session = self.generation;
        self.avatar_generations.clear();
        self.gadgets.clear();
        self.abilities.clear();
        self.skills.clear();
        self.active_avatar = None;
        self.active_mods.clear();
        self.gfv_state.clear();
        self.live_avatars.clear();
        self.scene_team.clear();
        self.monster_levels.clear();
        self.revision += 1;
    }

    /// Unpacks a `UnionCmdNotify` body into its inner `(cmd_id, body)` slices.
    pub fn unpack_union<'a>(&self, cmd_id: u16, body: &'a [u8]) -> Option<Vec<(u16, &'a [u8])>> {
        if cmd_id != self.profile.union.cmd {
            return None;
        }
        let message = Message::parse(body)?;
        let union = &self.profile.union;
        let mut out = Vec::new();
        for entry in message.messages(union.entry) {
            let Some(inner_cmd) = entry
                .varint(union.cmd_id)
                .and_then(|id| u16::try_from(id).ok())
            else {
                continue;
            };
            let inner_body = entry.bytes(union.body).unwrap_or(&[]);
            out.push((inner_cmd, inner_body));
        }
        Some(out)
    }

    /// Live avatar states seen in the current connection, keyed by session-unique entity id.
    pub fn live_avatars(&self) -> HashMap<u64, LiveAvatar> {
        self.live_avatars
            .iter()
            .map(|(&entity, live)| {
                let unique = self.unique(entity);
                let mut cloned = live.clone();
                cloned.entity = unique;
                (unique, cloned)
            })
            .collect()
    }

    /// Current connection's party entity ids in `SceneTeamUpdateNotify` slot order.
    pub fn scene_team(&self) -> Vec<u64> {
        self.scene_team.iter().map(|&e| self.unique(e)).collect()
    }

    /// Monster levels seen in the current connection, keyed by session-unique entity id.
    pub fn monster_levels(&self) -> HashMap<u64, u32> {
        self.monster_levels
            .iter()
            .map(|(&entity, &level)| (self.unique(entity), level))
            .collect()
    }

    /// Drains live equipment changes parsed from `AvatarEquipChangeNotify`.
    pub fn take_equip_changes(&mut self) -> Vec<EquipChange> {
        std::mem::take(&mut self.pending_equip_changes)
    }

    /// Snapshot of currently active avatar, modifiers, and GlobalFloatValues in this connection.
    pub fn snapshot(&self) -> InitialSnapshot {
        let mut mods: Vec<ActiveModSnapshot> = self
            .active_mods
            .iter()
            .map(|(&(entity, inst_mod), info)| ActiveModSnapshot {
                entity_key: self.unique(entity),
                inst_mod,
                target: info.target,
                ability: info.ability,
                mod_local: info.mod_local,
                caster: info.caster,
            })
            .collect();
        mods.sort_by_key(|m| (m.target, m.ability, m.mod_local, m.entity_key, m.inst_mod));

        let mut gfvs: Vec<GfvSnapshot> = self
            .gfv_state
            .iter()
            .filter_map(|(&(owner, ability, key), &val)| {
                let target = match entity_type(owner) {
                    ENTITY_AVATAR => Target::Entity(self.unique(owner)),
                    ENTITY_TEAM => Target::Team,
                    _ => return None,
                };
                Some(GfvSnapshot {
                    target,
                    ability,
                    key,
                    val,
                })
            })
            .collect();
        gfvs.sort_by_key(|g| (g.target, g.ability, g.key));

        InitialSnapshot {
            active: self.active_avatar.map(|entity| self.unique(entity)),
            mods,
            gfvs,
        }
    }

    /// Visit each client command separately, preserving order across slot replacements.
    pub fn client_messages<'a>(
        &self,
        cmd_id: u16,
        body: &'a [u8],
    ) -> impl Iterator<Item = (u16, Message<'a>)> + use<'a> {
        self.unpack_union(cmd_id, body)
            .into_iter()
            .flatten()
            .chain((cmd_id != self.profile.union.cmd).then_some((cmd_id, body)))
            .filter_map(|(id, bytes)| Some((id, Message::parse(bytes)?)))
    }

    #[cfg(test)]
    fn on_command(&mut self, cmd_id: u16, body: &[u8]) -> Vec<Tracked> {
        let mut tracked = Vec::new();
        for (cmd_id, message) in self.client_messages(cmd_id, body) {
            self.on_single(cmd_id, &message, &mut tracked);
        }
        tracked
    }

    /// Reused local combat slots receive a new ability initialization without a reconnect.
    /// Require conflicting assignments to distinct instances, so a partial announcement,
    /// a retransmission or an ordinary ability change does not wipe a warm avatar.
    pub fn reinitialized_avatar(&self, cmd_id: u16, message: &Message) -> Option<AvatarFacts> {
        let invoke = &self.profile.ability_invoke;
        if invoke.init_cmd == 0 || cmd_id != invoke.init_cmd {
            return None;
        }
        let entity = message.uint32(invoke.init_entity)?;
        if entity_type(entity) != ENTITY_AVATAR {
            return None;
        }
        let mut changed = HashSet::new();
        let mut abilities = BTreeSet::new();
        for entry in message.messages(*invoke.lists.get(&cmd_id)?) {
            if entry.uint32(invoke.entity) == Some(entity)
                && entry.varint(invoke.kind) == Some(invoke.add_ability)
                && let Some((instance, name)) = self.added_ability(&entry)
            {
                abilities.insert(name);
                if self
                    .abilities
                    .get(&(entity, instance))
                    .is_some_and(|old| *old != name)
                {
                    changed.insert(instance);
                }
            }
        }
        (changed.len() >= 2).then(|| AvatarFacts {
            entity: self.unique(entity),
            skills: Vec::new(),
            abilities: abilities.into_iter().collect(),
        })
    }

    pub fn cast(&self, cmd_id: u16, message: &Message) -> Option<(u32, u32)> {
        let cast = &self.profile.skill_cast;
        if cmd_id != cast.cmd {
            return None;
        }
        Some((message.uint32(cast.caster)?, message.uint32(cast.skill)?))
    }

    pub fn skills(&self, entity: u32) -> impl Iterator<Item = u32> + '_ {
        self.skills.get(&entity).into_iter().flatten().copied()
    }

    pub fn forget_skills(&mut self, entity: u32) {
        self.skills.remove(&entity);
        self.revision += 1;
    }

    /// A lobby slot can outlive its occupant. Never graft that avatar's live
    /// equipment onto a different character's cast.
    pub fn check_live_avatar(&mut self, entity: u32, avatar: u32) {
        if self
            .live_avatars
            .get(&entity)
            .is_some_and(|live| live.avatar != avatar)
        {
            self.live_avatars.remove(&entity);
        }
    }

    /// Begin a new occupant. A cast can prove a change even if the initialization
    /// packet was missed. In that case the new occupant may already have announced
    /// abilities, so keep the instance map.
    pub fn replace_avatar(&mut self, entity: u32, initialization: bool) -> Option<TelemetryEvent> {
        let old = Target::Entity(self.unique(entity));
        self.generation += 1;
        self.avatar_generations.insert(entity, self.generation);
        self.forget_skills(entity);
        if initialization {
            self.abilities.retain(|&(owner, _), _| owner != entity);
        }
        self.active_mods
            .retain(|_, m| m.target != old && m.caster != Some(old));
        self.gfv_state.retain(|&(owner, _, _), _| owner != entity);
        self.gadgets.retain(|_, (_, owner)| *owner != entity);
        (self.active_avatar == Some(entity)).then(|| TelemetryEvent::Switch {
            entity: self.unique(entity),
        })
    }

    /// A server to client command: learns avatar abilities the server synced directly (when the
    /// client does not send `add_ability` invokes for already-initialized entities) and tracks
    /// active avatar switches.
    pub fn on_server_command(&mut self, cmd_id: u16, body: &[u8]) -> Vec<TelemetryEvent> {
        let mut telemetry = Vec::new();
        if self.profile.server_abilities.is_none() {
            return telemetry;
        }
        let Some(message) = Message::parse(body) else {
            return telemetry;
        };
        if cmd_id != self.profile.union.cmd {
            self.on_server_single(cmd_id, &message, &mut telemetry);
            return telemetry;
        }

        let union = self.profile.union.clone();
        for entry in message.messages(union.entry) {
            let cmd_id = entry
                .varint(union.cmd_id)
                .and_then(|id| u16::try_from(id).ok());
            let body = Message::parse(entry.bytes(union.body).unwrap_or(&[]));
            if let (Some(cmd_id), Some(message)) = (cmd_id, body) {
                self.on_server_single(cmd_id, &message, &mut telemetry);
            }
        }
        telemetry
    }

    fn record_active_avatar(&mut self, entity: u32, telemetry: &mut Vec<TelemetryEvent>) {
        if self.active_avatar != Some(entity) {
            self.active_avatar = Some(entity);
            telemetry.push(TelemetryEvent::Switch {
                entity: self.unique(entity),
            });
        }
    }

    fn on_server_single(
        &mut self,
        cmd_id: u16,
        message: &Message,
        telemetry: &mut Vec<TelemetryEvent>,
    ) {
        let Some(server) = self.profile.server_abilities.clone() else {
            return;
        };
        let name_hash = self.profile.ability_invoke.name_hash;

        if cmd_id == server.team_cmd {
            self.scene_team.clear();
            for avatar in message.messages(server.team_avatar) {
                let Some(entity) = avatar.uint32(server.team_entity) else {
                    continue;
                };
                if entity_type(entity) == ENTITY_AVATAR {
                    self.scene_team.push(entity);
                    if server.team_on_scene != 0 && avatar.varint(server.team_on_scene) == Some(1) {
                        self.record_active_avatar(entity, telemetry);
                    }
                    if server.team_entity_info != 0
                        && let Some(info) = avatar.message(server.team_entity_info)
                    {
                        self.read_scene_avatar_info(entity, &info, &server);
                    }
                }
                if let Some(block) = avatar.message(server.control_block) {
                    for embryo in block.messages(server.embryo) {
                        if let (Some(instance), Some(name)) = (
                            embryo.uint32(server.embryo_id),
                            embryo.fixed32(server.embryo_hash),
                        ) {
                            self.record_ability(entity, instance, name);
                        }
                    }
                }
                if let Some(sync) = avatar.message(server.sync_state) {
                    self.read_applied_abilities(entity, &sync, &server, name_hash);
                }
            }
        } else if cmd_id == server.appear_cmd {
            let vision = (server.appear_vision != 0)
                .then(|| message.varint(server.appear_vision))
                .flatten();
            for info in message.messages(server.appear_entity_list) {
                let Some(entity) = info.uint32(server.appear_entity_id) else {
                    continue;
                };
                match entity_type(entity) {
                    ENTITY_AVATAR => {
                        if vision == Some(server.vision_replace) {
                            self.record_active_avatar(entity, telemetry);
                        }
                        self.read_scene_avatar_info(entity, &info, &server);
                        if let Some(sync) = info
                            .message(server.appear_ability_wrapper)
                            .and_then(|wrapper| wrapper.message(server.appear_sync_state))
                        {
                            self.read_applied_abilities(entity, &sync, &server, name_hash);
                        }
                    }
                    ENTITY_MONSTER => {
                        if let Some(level) = read_entity_level(&info, server.entity_props) {
                            self.monster_levels.insert(entity, level);
                        }
                    }
                    _ => {}
                }
            }
        } else if server.equip_change_cmd != 0 && cmd_id == server.equip_change_cmd {
            let Some(avatar_guid) = message.varint(server.equip_avatar_guid) else {
                return;
            };
            let Some(equip_type) = message.uint32(server.equip_type) else {
                return;
            };
            let equip_guid = message.varint(server.equip_item_guid).unwrap_or(0);
            let weapon = if server.equip_weapon != 0 {
                message
                    .message(server.equip_weapon)
                    .and_then(|w| parse_scene_weapon(&w))
            } else {
                None
            };
            self.pending_equip_changes.push(EquipChange {
                avatar_guid,
                equip_guid,
                equip_type,
                weapon,
            });
        }
    }

    fn read_scene_avatar_info(
        &mut self,
        entity: u32,
        info: &Message,
        server: &super::profile::ServerAbilities,
    ) {
        if server.entity_avatar == 0 {
            return;
        }
        let Some(avatar_msg) = info.message(server.entity_avatar) else {
            return;
        };
        let avatar_id = avatar_msg.uint32(2).unwrap_or(0);
        if avatar_id == 0 {
            return;
        }
        let uid = avatar_msg.uint32(1).unwrap_or(0);
        let depot = avatar_msg.uint32(6).unwrap_or(0);
        let constellation = avatar_msg.repeated_varints(7).len() as u32;
        let level = read_entity_level(info, server.entity_props).or_else(|| {
            self.live_avatars
                .get(&entity)
                .filter(|prev| prev.avatar == avatar_id && prev.uid == uid)
                .and_then(|prev| prev.level)
        });
        let weapon = avatar_msg.message(8).and_then(|w| parse_scene_weapon(&w));
        let reliquary_guids = avatar_msg
            .messages(9)
            .filter_map(|rel| rel.varint(2).filter(|&g| g != 0))
            .collect();
        let skill_levels = avatar_msg
            .messages(13)
            .filter_map(|entry| Some((entry.uint32(1)?, entry.uint32(2)?)))
            .collect();

        self.live_avatars.insert(
            entity,
            LiveAvatar {
                entity: self.unique(entity),
                uid,
                avatar: avatar_id,
                depot,
                level,
                constellation,
                weapon,
                reliquary_guids,
                skill_levels,
            },
        );
    }

    fn read_applied_abilities(
        &mut self,
        entity: u32,
        sync: &Message,
        server: &super::profile::ServerAbilities,
        name_hash: u32,
    ) {
        for applied in sync.messages(server.applied_ability) {
            let name = applied
                .message(server.applied_name)
                .and_then(|name| name.uint32(name_hash));
            if let (Some(instance), Some(name)) =
                (applied.uint32(server.applied_instance), name)
            {
                self.record_ability(entity, instance, name);
            }
        }
    }

    fn record_ability(&mut self, entity: u32, instance: u32, name: u32) {
        if self.abilities.insert((entity, instance), name) != Some(name) {
            self.revision += 1;
        }
    }

    pub fn on_single(&mut self, cmd_id: u16, message: &Message, tracked: &mut Vec<Tracked>) {
        let profile = &self.profile;
        if cmd_id == profile.skill_cast.cmd {
            if let Some((entity, skill)) = self.cast(cmd_id, message) {
                if self.skills.entry(entity).or_default().insert(skill) {
                    self.revision += 1;
                }
                tracked.push(Tracked::Event(Event::Cast { entity, skill }));
            }
        } else if cmd_id == profile.gadget_create.cmd {
            let create = &profile.gadget_create;
            if let (Some(entity), Some(config), Some(owner)) = (
                message.uint32(create.entity),
                message.uint32(create.config),
                message.uint32(create.owner),
            ) {
                self.gadgets.insert(entity, (config, owner));
            }
        } else if cmd_id == profile.combat_invoke.cmd {
            let entry_field = profile.combat_invoke.entry;
            let entries: Vec<_> = message.messages(entry_field).collect();
            for entry in entries {
                self.on_combat_invoke(&entry, tracked);
            }
        } else if cmd_id == profile.ability_invoke.cmd {
            if let Some(entry) = message.message(profile.ability_invoke.entry) {
                self.on_ability_invoke(&entry, tracked);
            }
        } else if let Some(&field) = profile.ability_invoke.lists.get(&cmd_id) {
            let entries: Vec<_> = message.messages(field).collect();
            // Local stages can reuse a monster ID without removing its last
            // aura. Their team initialization rebuilds the ability list from
            // instance 1. Empty syncs and partial updates must leave it alone.
            let invoke = &profile.ability_invoke;
            if cmd_id == invoke.init_cmd
                && let Some(team) = message.uint32(invoke.init_entity)
                && entity_type(team) == ENTITY_TEAM
                && entries.len() >= 2
                && entries.iter().enumerate().all(|(index, entry)| {
                    entry.uint32(invoke.entity) == Some(team)
                        && entry.varint(invoke.kind) == Some(invoke.add_ability)
                        && self
                            .added_ability(entry)
                            .is_some_and(|(id, _)| id as usize == index + 1)
                })
            {
                let mut ended: Vec<_> = self
                    .active_mods
                    .iter()
                    .filter(|(_, m)| matches!(m.caster, Some(Target::Elements(_))))
                    .map(|(&key, _)| key)
                    .collect();
                ended.sort_unstable();
                for (monster, instance) in ended {
                    self.remove_modifier(monster, instance, tracked);
                }
            }
            for entry in entries {
                self.on_ability_invoke(&entry, tracked);
            }
        }
    }

    fn on_combat_invoke(&mut self, entry: &Message, tracked: &mut Vec<Tracked>) {
        let invoke = &self.profile.combat_invoke;
        let Some(kind) = entry.varint(invoke.kind) else {
            return;
        };
        if kind == invoke.being_hit {
            if let Some(hit) = self.read_hit_entry(entry) {
                self.note_gadget_hit(&hit);
                tracked.push(Tracked::Event(Event::Hit(hit)));
            }
        } else if invoke.animator_state != 0
            && invoke.animator_entity != 0
            && kind == invoke.animator_state
            && let Some(entity) = entry
                .message(invoke.data)
                .and_then(|data| data.uint32(invoke.animator_entity))
            && entity_type(entity) == ENTITY_AVATAR
            && self.active_avatar != Some(entity)
        {
            self.active_avatar = Some(entity);
            tracked.push(Tracked::Telemetry(TelemetryEvent::Switch {
                entity: self.unique(entity),
            }));
        }
    }

    fn read_hit_entry(&self, entry: &Message) -> Option<Hit> {
        let invoke = &self.profile.combat_invoke;
        let result = &self.profile.attack_result;

        let attack = entry.message(invoke.data)?.message(invoke.attack_result)?;
        let attacker = attack.uint32(result.attacker)?;
        let damage = attack.float(result.damage)?;

        // The client also reports the hits its characters take, and hits on things that are
        // not opponents (ore, crates).
        let target = attack.uint32(result.target).unwrap_or(0);
        if entity_type(target) != ENTITY_MONSTER
            || entity_type(self.owner(attacker)) == ENTITY_MONSTER
        {
            return None;
        }

        let ability = &self.profile.ability;
        let source = match attack.message(result.ability) {
            Some(identifier) if identifier.uint32(ability.local_id).is_some() => Source::Ability {
                caster: identifier.uint32(ability.caster).unwrap_or(attacker),
                instance: identifier.uint32(ability.instance).unwrap_or(0),
                local: identifier.uint32(ability.local_id).unwrap_or(0),
            },
            _ => match attack.uint32(result.anim_event_hash) {
                Some(hash) => Source::AnimEvent(hash),
                None => Source::Unknown,
            },
        };

        let reaction = attack
            .uint32(result.amplify_reaction)
            .filter(|code| *code != 0)
            .or_else(|| {
                attack
                    .uint32(result.addhurt_reaction)
                    .filter(|code| *code != 0)
            })
            .and_then(HitReaction::from_game);

        Some(Hit {
            attacker,
            target,
            damage,
            crit: attack.varint(result.crit).unwrap_or(0) != 0,
            element: attack.uint32(result.element).unwrap_or(0),
            reaction,
            source,
            contributors: attack
                .packed_varints(result.contributors)
                .into_iter()
                .filter_map(|entity| u32::try_from(entity).ok())
                .collect(),
        })
    }

    fn note_gadget_hit(&mut self, hit: &Hit) {
        if let Source::Ability {
            caster,
            instance,
            local,
        } = hit.source
            && !self.abilities.contains_key(&(caster, instance))
            && let Some(&(gadget, _)) = self.gadgets.get(&caster)
            && self
                .gadget_hits
                .entry(gadget)
                .or_default()
                .insert((instance, local))
        {
            self.revision += 1;
        }
    }

    fn added_ability(&self, entry: &Message) -> Option<(u32, u32)> {
        let invoke = &self.profile.ability_invoke;
        let added = entry.message(invoke.data)?.message(invoke.added)?;
        let name = added.message(invoke.added_name)?.uint32(invoke.name_hash)?;
        Some((added.uint32(invoke.added_instance)?, name))
    }

    fn on_ability_invoke(&mut self, entry: &Message, tracked: &mut Vec<Tracked>) {
        let invoke = &self.profile.ability_invoke;
        let Some(kind) = entry.varint(invoke.kind) else {
            return;
        };
        let Some(entity) = entry.uint32(invoke.entity) else {
            return;
        };

        if kind == invoke.add_ability {
            let Some((instance, name)) = self.added_ability(entry) else {
                return;
            };
            self.record_ability(entity, instance, name);
        } else if invoke.mod_change != 0 && kind == invoke.mod_change {
            self.on_modifier_change(entity, entry, tracked);
        } else if kind == invoke.element_apply
            && invoke.element_apply != 0
            && entity_type(entity) == ENTITY_MONSTER
            && let Some(data) = entry.message(invoke.data)
            && let Some(incoming) = data.uint32(invoke.element_incoming)
        {
            tracked.push(Tracked::Telemetry(TelemetryEvent::Element {
                target: self.unique(entity),
                source: data.uint32(invoke.element_source).map(|id| self.unique(id)),
                incoming,
                existing: data.uint32(invoke.element_existing),
                reaction: data.uint32(invoke.element_reaction),
            }));
        } else if invoke.gfv_set != 0 && kind == invoke.gfv_set {
            self.on_gfv_set(entity, entry, tracked);
        } else if invoke.gfv_clear != 0 && kind == invoke.gfv_clear {
            self.on_gfv_clear(entity, entry, tracked);
        }
    }

    fn remove_modifier(&mut self, entity: u32, inst_mod: u32, tracked: &mut Vec<Tracked>) {
        if let Some(old) = self.active_mods.remove(&(entity, inst_mod)) {
            tracked.push(Tracked::Telemetry(TelemetryEvent::Mod {
                act: ModAction::Del,
                entity_key: self.unique(entity),
                inst_mod,
                target: old.target,
                ability: old.ability,
                mod_local: old.mod_local,
                caster: old.caster,
            }));
        }
    }

    fn on_modifier_change(&mut self, entity: u32, entry: &Message, tracked: &mut Vec<Tracked>) {
        let invoke = &self.profile.ability_invoke;
        let head = (invoke.head != 0)
            .then(|| entry.message(invoke.head))
            .flatten();
        let data = entry.message(invoke.data);

        let is_del = invoke.mod_action != 0
            && data.as_ref().and_then(|d| d.varint(invoke.mod_action)) == Some(invoke.mod_remove);
        let inst_mod = head
            .as_ref()
            .and_then(|h| {
                (invoke.head_inst_mod != 0)
                    .then(|| h.uint32(invoke.head_inst_mod))
                    .flatten()
            })
            .unwrap_or(0);

        if is_del {
            self.remove_modifier(entity, inst_mod, tracked);
            return;
        }

        let inst_ab = head
            .as_ref()
            .and_then(|h| {
                (invoke.head_inst_ab != 0)
                    .then(|| h.uint32(invoke.head_inst_ab))
                    .flatten()
            })
            .unwrap_or(0);
        let mod_local = head
            .as_ref()
            .and_then(|h| {
                (invoke.head_mod_local != 0)
                    .then(|| h.uint32(invoke.head_mod_local))
                    .flatten()
            })
            .filter(|&value| value != 0)
            .or_else(|| {
                data.as_ref().and_then(|d| {
                    (invoke.mod_local != 0)
                        .then(|| d.uint32(invoke.mod_local))
                        .flatten()
                })
            })
            .unwrap_or(0);
        let caster = head
            .as_ref()
            .and_then(|h| {
                (invoke.head_caster != 0)
                    .then(|| h.uint32(invoke.head_caster))
                    .flatten()
            })
            .filter(|&value| value != 0)
            .unwrap_or(entity);
        let parent_hash = data
            .as_ref()
            .and_then(|d| {
                (invoke.mod_parent != 0)
                    .then(|| d.message(invoke.mod_parent))
                    .flatten()
            })
            .and_then(|parent| parent.uint32(invoke.name_hash))
            .filter(|&hash| hash != 0);

        let caster_owner = self.owner(caster);
        let caster_target = match entity_type(caster_owner) {
            ENTITY_AVATAR => Some(Target::Entity(self.unique(caster_owner))),
            ENTITY_TEAM => Some(Target::Team),
            ENTITY_ELEMENTS if entity_type(entity) == ENTITY_MONSTER && inst_mod != 0 => {
                Some(Target::Elements(inst_ab))
            }
            _ => None,
        };
        // A monster can reuse a modifier slot without a delete, even for an
        // unrelated modifier we will not export. End the previous lifetime first.
        if entity_type(entity) == ENTITY_MONSTER && inst_mod != 0 {
            self.remove_modifier(entity, inst_mod, tracked);
        }
        let ability = if matches!(caster_target, Some(Target::Elements(_))) {
            // Scene abilities need no announcement. Preserve even unknown instances
            // and nonzero local indices so the site can resolve them later.
            parent_hash.unwrap_or(0)
        } else if let Some(hash) = parent_hash
            .or_else(|| self.abilities.get(&(caster, inst_ab)).copied())
            .or_else(|| self.abilities.get(&(entity, inst_ab)).copied())
            .or_else(|| self.abilities.get(&(caster_owner, inst_ab)).copied())
        {
            hash
        } else {
            return;
        };
        let target = match entity_type(entity) {
            ENTITY_AVATAR => Target::Entity(self.unique(entity)),
            ENTITY_TEAM => Target::Team,
            ENTITY_MONSTER if caster_target.is_some() => Target::Monster,
            _ => return,
        };

        let info = ActiveMod {
            target,
            ability,
            mod_local,
            caster: caster_target,
        };
        self.active_mods.insert((entity, inst_mod), info.clone());
        tracked.push(Tracked::Telemetry(TelemetryEvent::Mod {
            act: ModAction::Add,
            entity_key: self.unique(entity),
            inst_mod,
            target: info.target,
            ability: info.ability,
            mod_local: info.mod_local,
            caster: info.caster,
        }));
    }

    fn on_gfv_set(&mut self, entity: u32, entry: &Message, tracked: &mut Vec<Tracked>) {
        let invoke = &self.profile.ability_invoke;
        if invoke.gfv_key == 0 {
            return;
        }
        let Some(data) = entry.message(invoke.data) else {
            return;
        };
        let Some(key) = data
            .message(invoke.gfv_key)
            .and_then(|name| name.uint32(invoke.name_hash))
        else {
            return;
        };
        let val = (invoke.gfv_val != 0)
            .then(|| data.float(invoke.gfv_val))
            .flatten()
            .unwrap_or(0.0);
        if !val.is_finite() {
            return;
        }

        let owner = self.owner(entity);
        let target = match entity_type(owner) {
            ENTITY_AVATAR => Target::Entity(self.unique(owner)),
            ENTITY_TEAM => Target::Team,
            _ => return,
        };

        let inst_ab = (invoke.head != 0 && invoke.head_inst_ab != 0)
            .then(|| {
                entry
                    .message(invoke.head)
                    .and_then(|head| head.uint32(invoke.head_inst_ab))
            })
            .flatten()
            .unwrap_or(0);
        let ability = self.abilities.get(&(entity, inst_ab)).copied().unwrap_or(0);

        if let Some(&prev) = self.gfv_state.get(&(owner, ability, key))
            && (prev - val).abs() < 1e-6
        {
            return;
        }
        self.gfv_state.insert((owner, ability, key), val);
        tracked.push(Tracked::Telemetry(TelemetryEvent::Gfv {
            act: GfvAction::Set,
            target,
            ability,
            key,
            val: Some(val),
        }));
    }

    fn on_gfv_clear(&mut self, entity: u32, entry: &Message, tracked: &mut Vec<Tracked>) {
        let invoke = &self.profile.ability_invoke;
        if invoke.gfv_key == 0 {
            return;
        }
        let Some(key) = entry
            .message(invoke.data)
            .and_then(|data| data.message(invoke.gfv_key))
            .and_then(|name| name.uint32(invoke.name_hash))
        else {
            return;
        };

        let owner = self.owner(entity);
        let target = match entity_type(owner) {
            ENTITY_AVATAR => Target::Entity(self.unique(owner)),
            ENTITY_TEAM => Target::Team,
            _ => return,
        };

        let mut cleared: Vec<u32> = self
            .gfv_state
            .keys()
            .filter_map(|&(o, ab, k)| (o == owner && k == key).then_some(ab))
            .collect();
        cleared.sort_unstable();
        for ability in cleared {
            self.gfv_state.remove(&(owner, ability, key));
            tracked.push(Tracked::Telemetry(TelemetryEvent::Gfv {
                act: GfvAction::Clr,
                target,
                ability,
                key,
                val: None,
            }));
        }
    }

    /// Follows a summon or projectile back to whatever created it, normally an avatar.
    fn owner(&self, mut entity: u32) -> u32 {
        // Ownership chains are two or three long; the bound only guards against a loop.
        for _ in 0..8 {
            match self.gadgets.get(&entity) {
                Some(&(_, owner)) if owner != entity => entity = owner,
                _ => break,
            }
        }
        entity
    }

    /// An entity's id in the recording: a connection's ids start over with the next.
    pub fn unique(&self, entity: u32) -> u64 {
        let generation = self
            .avatar_generations
            .get(&entity)
            .copied()
            .unwrap_or(self.session);
        u64::from(generation) << 32 | u64::from(entity)
    }

    /// An event of the current connection, with what the connection has said so far.
    pub fn seen(&self, event: &Event) -> Seen {
        match event {
            Event::Cast { entity, .. } => Seen {
                who: self.unique(*entity),
                target: 0,
                origin: None,
                contributors: Vec::new(),
            },
            Event::Hit(hit) => Seen {
                who: self.unique(self.owner(hit.attacker)),
                target: self.unique(hit.target),
                origin: self.origin(&hit.source),
                contributors: hit
                    .contributors
                    .iter()
                    .map(|entity| self.unique(*entity))
                    .collect(),
            },
        }
    }

    fn origin(&self, source: &Source) -> Option<Origin> {
        let (caster, instance, local) = match *source {
            Source::Ability {
                caster,
                instance,
                local,
            } => (caster, instance, local),
            Source::AnimEvent(anim) => return Some(Origin::Anim { anim }),
            Source::Unknown => return None,
        };

        Some(
            if let Some(&ability) = self.abilities.get(&(caster, instance)) {
                Origin::Ability { ability, local }
            } else if let Some(&(gadget, _)) = self.gadgets.get(&caster) {
                Origin::Gadget {
                    gadget,
                    instance,
                    local,
                }
            } else {
                match entity_type(caster) {
                    ENTITY_ELEMENTS => Origin::Scene {
                        scene: Scene::Elements,
                        instance,
                        local,
                    },
                    ENTITY_LEVEL => Origin::Scene {
                        scene: Scene::Level,
                        instance,
                        local,
                    },
                    kind => Origin::Other {
                        caster: kind,
                        caster_entity: Some(self.unique(caster)),
                        instance,
                        local,
                    },
                }
            },
        )
    }

    /// What the avatar entities of the current connection have said of themselves.
    pub fn avatars(&self) -> Vec<AvatarFacts> {
        let mut abilities: HashMap<u32, BTreeSet<u32>> = HashMap::new();
        for (&(entity, _), &name) in &self.abilities {
            if entity_type(entity) == ENTITY_AVATAR {
                abilities.entry(entity).or_default().insert(name);
            }
        }

        let mut entities: BTreeSet<u32> = abilities.keys().copied().collect();
        entities.extend(
            self.skills
                .keys()
                .filter(|entity| entity_type(**entity) == ENTITY_AVATAR),
        );
        entities
            .into_iter()
            .map(|entity| AvatarFacts {
                entity: self.unique(entity),
                skills: self
                    .skills
                    .get(&entity)
                    .map(|skills| skills.iter().copied().collect())
                    .unwrap_or_default(),
                abilities: abilities
                    .get(&entity)
                    .map(|names| names.iter().copied().collect())
                    .unwrap_or_default(),
            })
            .collect()
    }
}

const PROP_LEVEL: u32 = 4001;

fn parse_scene_weapon(w: &Message) -> Option<WeaponBuild> {
    let id = w.uint32(3)?;
    if id == 0 {
        return None;
    }
    let level = w.uint32(5).unwrap_or(1);
    let ascension = w.uint32(6).unwrap_or(0);
    let refinement = w
        .messages(8)
        .find_map(|entry| entry.uint32(2).map(|v| v + 1))
        .unwrap_or(1);
    Some(WeaponBuild {
        id,
        level,
        ascension,
        refinement,
    })
}

fn read_entity_level(info: &Message, props_field: u32) -> Option<u32> {
    if props_field == 0 {
        return None;
    }
    for entry in info.messages(props_field) {
        if entry.uint32(1) == Some(PROP_LEVEL)
            && let Some(prop) = entry.message(2)
            && let Some(level) = prop.uint32(4).or_else(|| prop.uint32(2))
            && level > 0
        {
            return Some(level);
        }
    }
    None
}

/// Commands as the 7.3 client sends them (data/rotation_profile.json), for tests.
#[cfg(test)]
pub mod testing {
    use super::super::wire::build::{bytes, fixed32, float, varint, varint_bytes};

    pub const MONSTER: u32 = 0x1000_001f;

    pub fn name_hash(name: &str) -> u32 {
        name.bytes().fold(0u32, |hash, byte| {
            u32::from(byte).wrapping_add(hash.wrapping_mul(131))
        })
    }

    pub fn cast(entity: u32, skill: u32) -> (u16, Vec<u8>) {
        (
            20286,
            [varint(7, entity.into()), varint(5, skill.into())].concat(),
        )
    }

    pub fn gadget(entity: u32, config: u32, owner: u32) -> (u16, Vec<u8>) {
        let body = [
            varint(11, entity.into()),
            varint(12, config.into()),
            varint(2, owner.into()),
        ];
        (20129, body.concat())
    }

    pub fn announce(entity: u32, instance: u32, ability: &str) -> (u16, Vec<u8>) {
        let added = [
            bytes(1, &varint(2, name_hash(ability).into())),
            varint(4, instance.into()),
        ]
        .concat();
        let entry = [
            varint(7, 13),
            bytes(14, &bytes(2, &added)),
            varint(12, entity.into()),
        ]
        .concat();
        (
            27029,
            [varint(6, entity.into()), bytes(1, &entry)].concat(),
        )
    }

    /// `SceneTeamUpdateNotify` (6295), with each avatar's `(entity, embryos, applied)`.
    pub fn team_update(
        avatars: &[(u32, &[(u32, &str)], &[(u32, &str)])],
    ) -> (u16, Vec<u8>) {
        let mut body = Vec::new();
        for &(entity, embryos, applied) in avatars {
            let mut avatar = varint(1, entity.into());
            if !embryos.is_empty() {
                let mut block = Vec::new();
                for &(id, name) in embryos {
                    let embryo = [varint(1, id.into()), fixed32(2, name_hash(name))].concat();
                    block.extend(bytes(1, &embryo));
                }
                avatar.extend(bytes(3, &block));
            }
            if !applied.is_empty() {
                let mut sync = varint(1, 1);
                for &(instance, name) in applied {
                    let entry = [
                        bytes(1, &varint(2, name_hash(name).into())),
                        varint(4, instance.into()),
                    ]
                    .concat();
                    sync.extend(bytes(3, &entry));
                }
                avatar.extend(bytes(12, &sync));
            }
            body.extend(bytes(10, &avatar));
        }
        (6295, body)
    }

    /// `SceneEntityAppearNotify` (23648) for one entity and its `applied_abilities`.
    pub fn entity_appear(entity: u32, applied: &[(u32, &str)]) -> (u16, Vec<u8>) {
        let mut sync = varint(1, 1);
        for &(instance, name) in applied {
            let entry = [
                bytes(1, &varint(2, name_hash(name).into())),
                varint(4, instance.into()),
            ]
            .concat();
            sync.extend(bytes(3, &entry));
        }
        let info = [varint(2, entity.into()), bytes(21, &bytes(1, &sync))].concat();
        (23648, bytes(7, &info))
    }

    /// `CombatInvocationsNotify` (4369) reporting an avatar animator state change (`kind = 7`).
    pub fn animator_state(entity: u32) -> (u16, Vec<u8>) {
        let entry = [varint(5, 7), bytes(4, &varint(1, entity.into()))].concat();
        (4369, bytes(11, &entry))
    }

    /// `SceneEntityAppearNotify` (23648) with an explicit `VisionType` (e.g. 3 = `VISION_REPLACE`).
    pub fn entity_switch(entity: u32, vision: u64) -> (u16, Vec<u8>) {
        let info = varint(2, entity.into());
        (23648, [bytes(7, &info), varint(11, vision)].concat())
    }

    /// `AbilityInvocationFixedNotify` (6247) adding a modifier (`kind = 1, action = 0`).
    pub fn mod_add(
        entity: u32,
        inst_mod: u32,
        inst_ab: u32,
        mod_local: u32,
        caster: Option<u32>,
        parent_ability: Option<&str>,
    ) -> (u16, Vec<u8>) {
        let mut head = [
            varint(1, mod_local.into()),
            varint(5, inst_mod.into()),
            varint(7, inst_ab.into()),
        ]
        .concat();
        if let Some(caster) = caster {
            head.extend(varint(15, caster.into()));
        }
        let mut data = Vec::new();
        if let Some(parent) = parent_ability {
            data.extend(bytes(5, &varint(2, name_hash(parent).into())));
        }
        let entry = [
            varint(7, 1),
            bytes(14, &data),
            bytes(1, &head),
            varint(12, entity.into()),
        ]
        .concat();
        (6247, bytes(12, &entry))
    }

    /// `AbilityInvocationFixedNotify` (6247) removing a modifier (`kind = 1, action = 1`).
    pub fn mod_del(entity: u32, inst_mod: u32) -> (u16, Vec<u8>) {
        let head = varint(5, inst_mod.into());
        let data = varint(3, 1);
        let entry = [
            varint(7, 1),
            bytes(14, &data),
            bytes(1, &head),
            varint(12, entity.into()),
        ]
        .concat();
        (6247, bytes(12, &entry))
    }

    /// `AbilityInvocationFixedNotify` (6247) setting a GlobalFloatValue (`kind = 4`).
    pub fn gfv_set(entity: u32, inst_ab: u32, key: u32, val: f32) -> (u16, Vec<u8>) {
        let head = varint(7, inst_ab.into());
        let data = [bytes(1, &varint(2, key.into())), float(3, val)].concat();
        let entry = [
            varint(7, 4),
            bytes(14, &data),
            bytes(1, &head),
            varint(12, entity.into()),
        ]
        .concat();
        (6247, bytes(12, &entry))
    }

    /// `AbilityInvocationFixedNotify` (6247) clearing a GlobalFloatValue (`kind = 7`).
    pub fn gfv_clear(entity: u32, key: u32) -> (u16, Vec<u8>) {
        let data = bytes(1, &varint(2, key.into()));
        let entry = [varint(7, 7), bytes(14, &data), varint(12, entity.into())].concat();
        (6247, bytes(12, &entry))
    }

    pub struct HitSpec {
        pub attacker: u32,
        pub target: u32,
        pub damage: f32,
        pub crit: bool,
        pub element: u64,
        /// Game `ElementReactionType` on the hit (2 = Vaporize, 7 = Melt, 34 = Aggravate, 35 = Spread).
        pub reaction: u32,
        /// (caster, instance, local id)
        pub ability: Option<(u32, u32, u32)>,
        pub anim_event: Option<&'static str>,
        pub contributors: Vec<u32>,
    }

    impl HitSpec {
        /// A critical Geo hit of 1000 on a monster, of nothing in particular.
        pub fn by(attacker: u32) -> Self {
            Self {
                attacker,
                target: MONSTER,
                damage: 1000.0,
                crit: true,
                element: 8,
                reaction: 0,
                ability: None,
                anim_event: None,
                contributors: Vec::new(),
            }
        }
    }

    pub fn hit(spec: HitSpec) -> (u16, Vec<u8>) {
        let mut attack = [
            varint(12, spec.attacker.into()),
            varint(2, spec.element),
            varint(9, spec.target.into()),
            float(14, spec.damage),
        ]
        .concat();
        if spec.crit {
            attack.extend(varint(6, 1));
        }
        if spec.reaction != 0 {
            attack.extend(varint(50, spec.reaction.into()));
            attack.extend(varint(393, spec.reaction.into()));
        }
        if let Some((caster, instance, local_id)) = spec.ability {
            let identifier = [
                varint(5, caster.into()),
                varint(9, instance.into()),
                varint(15, local_id.into()),
            ];
            attack.extend(bytes(10, &identifier.concat()));
        }
        if let Some(event) = spec.anim_event {
            attack.extend(varint(948, name_hash(event).into()));
        }
        if !spec.contributors.is_empty() {
            let packed: Vec<u8> = spec
                .contributors
                .iter()
                .flat_map(|entity| varint_bytes((*entity).into()))
                .collect();
            attack.extend(bytes(1339, &packed));
        }
        let entry = [varint(5, 1), bytes(4, &bytes(10, &attack))].concat();
        (4369, bytes(11, &entry))
    }

    /// Several commands batched the way the client sends its combat traffic.
    pub fn union(commands: &[(u16, Vec<u8>)]) -> (u16, Vec<u8>) {
        let body = commands
            .iter()
            .flat_map(|(cmd_id, body)| {
                bytes(10, &[varint(10, (*cmd_id).into()), bytes(1, body)].concat())
            })
            .collect();
        (4746, body)
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    const AVATAR: u32 = 0x0800_0008;
    const SUMMON: u32 = 0xa030_0412;

    fn tracker() -> Tracker {
        Tracker::new(Profile::load().unwrap())
    }

    fn feed(tracker: &mut Tracker, command: (u16, Vec<u8>)) -> Vec<Event> {
        tracker
            .on_command(command.0, &command.1)
            .into_iter()
            .filter_map(|item| match item {
                Tracked::Event(event) => Some(event),
                Tracked::Telemetry(_) => None,
            })
            .collect()
    }

    fn feed_telemetry(tracker: &mut Tracker, command: (u16, Vec<u8>)) -> Vec<TelemetryEvent> {
        tracker
            .on_command(command.0, &command.1)
            .into_iter()
            .filter_map(|item| match item {
                Tracked::Telemetry(ev) => Some(ev),
                Tracked::Event(_) => None,
            })
            .collect()
    }

    fn only_hit(tracker: &mut Tracker, spec: HitSpec) -> Seen {
        let events = feed(tracker, hit(spec));
        assert_eq!(events.len(), 1);
        tracker.seen(&events[0])
    }

    #[test]
    fn a_hit_says_what_made_it_without_any_game_data() {
        let mut tracker = tracker();
        feed(&mut tracker, announce(AVATAR, 13, "Some_Ability"));
        feed(&mut tracker, gadget(SUMMON, 41130001, AVATAR));

        let announced = HitSpec {
            ability: Some((AVATAR, 13, 35371)),
            ..HitSpec::by(AVATAR)
        };
        assert_eq!(
            only_hit(&mut tracker, announced).origin,
            Some(Origin::Ability {
                ability: name_hash("Some_Ability"),
                local: 35371
            })
        );

        // A summon announces nothing: its id and the ability's number are all there is. The
        // hit is its owner's.
        let summoned = HitSpec {
            ability: Some((SUMMON, 3, 163851)),
            ..HitSpec::by(SUMMON)
        };
        let seen = only_hit(&mut tracker, summoned);
        assert_eq!(seen.who, u64::from(AVATAR));
        assert_eq!(
            seen.origin,
            Some(Origin::Gadget {
                gadget: 41130001,
                instance: 3,
                local: 163851
            })
        );

        let animated = HitSpec {
            anim_event: Some("ATK01"),
            ..HitSpec::by(AVATAR)
        };
        assert_eq!(
            only_hit(&mut tracker, animated).origin,
            Some(Origin::Anim {
                anim: name_hash("ATK01")
            })
        );

        // The scene's own entities, and an entity of a kind nothing is known of.
        for (caster, origin) in [
            (
                0x9810_0001,
                Origin::Scene {
                    scene: Scene::Elements,
                    instance: 14,
                    local: 65539,
                },
            ),
            (
                0x5800_010c,
                Origin::Scene {
                    scene: Scene::Level,
                    instance: 14,
                    local: 65539,
                },
            ),
            (
                0x4800_0001,
                Origin::Other {
                    caster: 9,
                    caster_entity: Some(0x4800_0001),
                    instance: 14,
                    local: 65539,
                },
            ),
        ] {
            let spec = HitSpec {
                ability: Some((caster, 14, 65539)),
                ..HitSpec::by(AVATAR)
            };
            assert_eq!(only_hit(&mut tracker, spec).origin, Some(origin));
        }

        assert_eq!(only_hit(&mut tracker, HitSpec::by(AVATAR)).origin, None);
    }

    #[test]
    fn hits_taken_and_hits_on_objects_are_not_events() {
        let mut tracker = tracker();
        // A monster hitting the character, and the character hitting a gadget.
        let taken = HitSpec {
            target: AVATAR,
            ..HitSpec::by(MONSTER)
        };
        let object = HitSpec {
            target: 0x2000_0010,
            ..HitSpec::by(AVATAR)
        };
        assert!(feed(&mut tracker, hit(taken)).is_empty());
        assert!(feed(&mut tracker, hit(object)).is_empty());
    }

    #[test]
    fn a_batch_is_unpacked_only_under_the_batch_commands_id() {
        // A hit on its own is one field holding a number and a blob, the same shape as a
        // batch of one command: only the command id tells them apart.
        let mut tracker = tracker();
        assert_eq!(feed(&mut tracker, hit(HitSpec::by(AVATAR))).len(), 1);
        assert_eq!(
            feed(
                &mut tracker,
                union(&[cast(AVATAR, 11261), hit(HitSpec::by(AVATAR))])
            )
            .len(),
            2
        );
        // A batch under another command's id is nothing.
        let batch = union(&[hit(HitSpec::by(AVATAR))]).1;
        assert!(feed(&mut tracker, (4242, batch)).is_empty());
    }

    #[test]
    fn an_avatar_is_described_by_its_skills_and_abilities() {
        let mut tracker = tracker();
        feed(&mut tracker, announce(AVATAR, 2, "B_Ability"));
        feed(&mut tracker, announce(AVATAR, 1, "A_Ability"));
        feed(&mut tracker, cast(AVATAR, 11262));
        feed(&mut tracker, cast(AVATAR, 11261));
        feed(&mut tracker, cast(AVATAR, 11262));
        // A summon's abilities say nothing of a character.
        feed(&mut tracker, announce(SUMMON, 1, "Summon_Ability"));

        let mut abilities = vec![name_hash("A_Ability"), name_hash("B_Ability")];
        abilities.sort_unstable();
        assert_eq!(
            tracker.avatars(),
            [AvatarFacts {
                entity: u64::from(AVATAR),
                skills: vec![11261, 11262],
                abilities,
            }]
        );
    }

    #[test]
    fn a_new_connection_starts_over_with_ids_of_its_own() {
        let mut tracker = tracker();
        feed(&mut tracker, announce(AVATAR, 13, "Some_Ability"));
        let spec = || HitSpec {
            ability: Some((AVATAR, 13, 7)),
            ..HitSpec::by(AVATAR)
        };
        let before = only_hit(&mut tracker, spec());

        tracker.new_connection();
        let after = only_hit(&mut tracker, spec());
        assert_ne!(before.who, after.who);
        assert_eq!(after.who & 0xffff_ffff, u64::from(AVATAR));
        // What the old connection announced is gone with it.
        assert_eq!(
            after.origin,
            Some(Origin::Other {
                caster: ENTITY_AVATAR,
                caster_entity: Some((1u64 << 32) | u64::from(AVATAR)),
                instance: 13,
                local: 7
            })
        );
        assert!(tracker.avatars().is_empty());
    }

    #[test]
    fn a_hit_carries_its_amplifying_or_additive_reaction() {
        let mut tracker = tracker();
        for (code, expected) in [
            (0, None),
            (2, Some(HitReaction::Vaporize)),
            (7, Some(HitReaction::Melt)),
            (34, Some(HitReaction::Aggravate)),
            (35, Some(HitReaction::Spread)),
            (99, None),
        ] {
            let events = feed(
                &mut tracker,
                hit(HitSpec {
                    reaction: code,
                    ..HitSpec::by(AVATAR)
                }),
            );
            let Event::Hit(hit) = &events[0] else {
                panic!("expected a hit");
            };
            assert_eq!(hit.reaction, expected, "reaction code {code}");
        }
    }

    #[test]
    fn server_team_and_appear_commands_teach_avatar_abilities() {
        let mut tracker = tracker();
        let other_avatar: u32 = 0x0800_0006;

        // `SceneTeamUpdateNotify` (1144): embryos on one avatar, applied_abilities on another.
        let (cmd, body) = team_update(&[
            (AVATAR, &[(18, "Avatar_Embryo_Ability")], &[]),
            (other_avatar, &[], &[(37, "Avatar_Applied_Ability")]),
        ]);
        tracker.on_server_command(cmd, &body);

        // `SceneEntityAppearNotify` (4469) batched in a union: avatar is learned, summon is not.
        let (cmd, body) = union(&[
            entity_appear(AVATAR, &[(19, "Avatar_Appear_Ability")]),
            entity_appear(SUMMON, &[(1, "Summon_Ignored_Ability")]),
        ]);
        tracker.on_server_command(cmd, &body);

        // Compressed / non-protobuf server bytes are ignored cleanly.
        tracker.on_server_command(4746, &[0x51, 0x9a, 0x30, 0x77, 0xff]);

        for (caster, instance, name) in [
            (AVATAR, 18, "Avatar_Embryo_Ability"),
            (AVATAR, 19, "Avatar_Appear_Ability"),
            (other_avatar, 37, "Avatar_Applied_Ability"),
        ] {
            let seen = only_hit(
                &mut tracker,
                HitSpec {
                    ability: Some((caster, instance, 529)),
                    ..HitSpec::by(caster)
                },
            );
            assert_eq!(
                seen.origin,
                Some(Origin::Ability {
                    ability: name_hash(name),
                    local: 529,
                })
            );
        }

        // The summon was not added to `abilities`, so its hits still fall through to `Gadget`.
        feed(&mut tracker, gadget(SUMMON, 41130001, AVATAR));
        let seen = only_hit(
            &mut tracker,
            HitSpec {
                ability: Some((SUMMON, 1, 529)),
                ..HitSpec::by(SUMMON)
            },
        );
        assert_eq!(
            seen.origin,
            Some(Origin::Gadget {
                gadget: 41130001,
                instance: 1,
                local: 529,
            })
        );
    }

    #[test]
    fn switches_modifiers_and_global_values_are_tracked_and_filtered() {
        const OTHER: u32 = 0x0800_000a;
        const TEAM: u32 = 0x4800_0001;
        let mut tracker = tracker();

        // Active avatar switches: non-replace 4469 spawns (e.g. Hallworld/co-op vision=9) are
        // ignored; client-side CombatInvoke animator_state (kind=7) and server VISION_REPLACE (3)
        // both track switches and deduplicate repeats.
        let (cmd, body) = entity_switch(AVATAR, 9);
        assert!(tracker.on_server_command(cmd, &body).is_empty());
        assert_eq!(
            feed_telemetry(&mut tracker, animator_state(AVATAR)),
            [TelemetryEvent::Switch {
                entity: u64::from(AVATAR)
            }]
        );
        assert!(feed_telemetry(&mut tracker, animator_state(AVATAR)).is_empty());
        assert!(feed_telemetry(&mut tracker, animator_state(MONSTER)).is_empty());
        let (cmd, body) = entity_switch(MONSTER, 3);
        assert!(tracker.on_server_command(cmd, &body).is_empty());
        let (cmd, body) = entity_switch(OTHER, 3);
        assert_eq!(
            tracker.on_server_command(cmd, &body),
            [TelemetryEvent::Switch {
                entity: u64::from(OTHER)
            }]
        );
        assert!(tracker.on_server_command(cmd, &body).is_empty());

        // Announced abilities + gadget ownership.
        feed(&mut tracker, announce(AVATAR, 5, "Avatar_Nicole_ElementalArt"));
        feed(&mut tracker, announce(TEAM, 2, "Relic_6.6_Nicole"));
        feed(&mut tracker, gadget(SUMMON, 41089013, AVATAR));

        // Avatar self modifier add & del.
        let added = feed_telemetry(
            &mut tracker,
            mod_add(AVATAR, 10, 5, 15, None, None),
        );
        assert_eq!(
            added,
            [TelemetryEvent::Mod {
                act: ModAction::Add,
                entity_key: u64::from(AVATAR),
                inst_mod: 10,
                target: Target::Entity(u64::from(AVATAR)),
                ability: name_hash("Avatar_Nicole_ElementalArt"),
                mod_local: 15,
                caster: Some(Target::Entity(u64::from(AVATAR))),
            }]
        );

        // Team entity modifier -> Target::Team.
        let team_mod = feed_telemetry(
            &mut tracker,
            mod_add(TEAM, 1, 2, 18, Some(AVATAR), None),
        );
        assert_eq!(
            team_mod,
            [TelemetryEvent::Mod {
                act: ModAction::Add,
                entity_key: u64::from(TEAM),
                inst_mod: 1,
                target: Target::Team,
                ability: name_hash("Relic_6.6_Nicole"),
                mod_local: 18,
                caster: Some(Target::Entity(u64::from(AVATAR))),
            }]
        );

        // Monster debuff cast by avatar's summon -> Target::Monster; monster self-mod -> ignored.
        let debuff = feed_telemetry(
            &mut tracker,
            mod_add(MONSTER, 7, 0, 3, Some(SUMMON), Some("Avatar_Debuff_Ability")),
        );
        assert_eq!(
            debuff,
            [TelemetryEvent::Mod {
                act: ModAction::Add,
                entity_key: u64::from(MONSTER),
                inst_mod: 7,
                target: Target::Monster,
                ability: name_hash("Avatar_Debuff_Ability"),
                mod_local: 3,
                caster: Some(Target::Entity(u64::from(AVATAR))),
            }]
        );
        assert!(
            feed_telemetry(
                &mut tracker,
                mod_add(MONSTER, 8, 0, 1, Some(MONSTER), Some("Monster_AI_Mod")),
            )
            .is_empty()
        );

        // GFV on avatar's summon attributes to owner avatar and deduplicates unchanged floats.
        let gfv = feed_telemetry(&mut tracker, gfv_set(SUMMON, 0, 3499109537, 4.0));
        assert_eq!(
            gfv,
            [TelemetryEvent::Gfv {
                act: GfvAction::Set,
                target: Target::Entity(u64::from(AVATAR)),
                ability: 0,
                key: 3499109537,
                val: Some(4.0),
            }]
        );
        assert!(
            feed_telemetry(&mut tracker, gfv_set(SUMMON, 0, 3499109537, 4.0)).is_empty(),
            "unchanged GFV must be deduplicated"
        );

        // Snapshot captures active avatar, active mods, and active GFVs.
        let snap = tracker.snapshot();
        assert_eq!(snap.active, Some(u64::from(OTHER)));
        assert_eq!(snap.mods.len(), 3);
        assert_eq!(snap.gfvs.len(), 1);
        assert_eq!(snap.gfvs[0].val, 4.0);

        // Removing modifier resolves ability/local from active_mods; clearing GFV emits Clr once.
        let removed = feed_telemetry(&mut tracker, mod_del(AVATAR, 10));
        assert_eq!(
            removed,
            [TelemetryEvent::Mod {
                act: ModAction::Del,
                entity_key: u64::from(AVATAR),
                inst_mod: 10,
                target: Target::Entity(u64::from(AVATAR)),
                ability: name_hash("Avatar_Nicole_ElementalArt"),
                mod_local: 15,
                caster: Some(Target::Entity(u64::from(AVATAR))),
            }]
        );
        let cleared = feed_telemetry(&mut tracker, gfv_clear(AVATAR, 3499109537));
        assert_eq!(
            cleared,
            [TelemetryEvent::Gfv {
                act: GfvAction::Clr,
                target: Target::Entity(u64::from(AVATAR)),
                ability: 0,
                key: 3499109537,
                val: None,
            }]
        );
        // Clearing an already-absent GFV emits nothing.
        assert!(feed_telemetry(&mut tracker, gfv_clear(AVATAR, 3499109537)).is_empty());

        // New connection clears all tracked telemetry state.
        tracker.new_connection();
        assert_eq!(tracker.snapshot(), InitialSnapshot::default());
    }
}
