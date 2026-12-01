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

/// An event's entities and origin, worked out with what its connection has said so far.
/// Entity ids here are unique in the recording: a connection's ids start over with the next.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    /// Who cast or hit: for a hit, the entity at the end of the chain of whatever created the
    /// attacker, normally a character.
    pub who: u64,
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
    /// Counts the connections.
    session: u32,
    /// Summon or projectile entity -> (gadget id, the entity that created it).
    gadgets: HashMap<u32, (u32, u32)>,
    /// (entity, ability number) -> hash of the ability's name, as the entity announced it.
    abilities: HashMap<(u32, u32), u32>,
    /// Entity -> the skills it cast.
    skills: HashMap<u32, BTreeSet<u32>>,
    /// Gadget id -> the (ability number, position) pairs its hits named. Not every gadget
    /// numbers its abilities from 1, and nothing but its hits says from what.
    gadget_hits: HashMap<u32, HashSet<(u32, u32)>>,
    /// Grows whenever something is learned that changes what earlier events come to.
    revision: u64,
}

impl Tracker {
    pub fn new(profile: Profile) -> Self {
        Self {
            profile,
            session: 0,
            gadgets: HashMap::new(),
            abilities: HashMap::new(),
            skills: HashMap::new(),
            gadget_hits: HashMap::new(),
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

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn gadget_hits(&self) -> &HashMap<u32, HashSet<(u32, u32)>> {
        &self.gadget_hits
    }

    /// The game connected anew: its entity ids start over.
    pub fn new_connection(&mut self) {
        self.session += 1;
        self.gadgets.clear();
        self.abilities.clear();
        self.skills.clear();
        self.revision += 1;
    }

    /// A client to server command. Returns the casts and hits in it.
    pub fn on_command(&mut self, cmd_id: u16, body: &[u8]) -> Vec<Event> {
        let mut events = Vec::new();
        let Some(message) = Message::parse(body) else {
            return events;
        };
        if cmd_id != self.profile.union.cmd {
            self.on_single(cmd_id, &message, &mut events);
            return events;
        }

        let union = self.profile.union.clone();
        for entry in message.messages(union.entry) {
            let cmd_id = entry
                .varint(union.cmd_id)
                .and_then(|id| u16::try_from(id).ok());
            // The body is absent when the wrapped command is empty.
            let body = Message::parse(entry.bytes(union.body).unwrap_or(&[]));
            if let (Some(cmd_id), Some(message)) = (cmd_id, body) {
                self.on_single(cmd_id, &message, &mut events);
            }
        }
        events
    }

    /// A server to client command: learns avatar abilities the server synced directly (when the
    /// client does not send `add_ability` invokes for already-initialized entities).
    pub fn on_server_command(&mut self, cmd_id: u16, body: &[u8]) {
        if self.profile.server_abilities.is_none() {
            return;
        }
        let Some(message) = Message::parse(body) else {
            return;
        };
        if cmd_id != self.profile.union.cmd {
            self.on_server_single(cmd_id, &message);
            return;
        }

        let union = self.profile.union.clone();
        for entry in message.messages(union.entry) {
            let cmd_id = entry
                .varint(union.cmd_id)
                .and_then(|id| u16::try_from(id).ok());
            let body = Message::parse(entry.bytes(union.body).unwrap_or(&[]));
            if let (Some(cmd_id), Some(message)) = (cmd_id, body) {
                self.on_server_single(cmd_id, &message);
            }
        }
    }

    fn on_server_single(&mut self, cmd_id: u16, message: &Message) {
        let Some(server) = self.profile.server_abilities.clone() else {
            return;
        };
        let name_hash = self.profile.ability_invoke.name_hash;

        if cmd_id == server.team_cmd {
            for avatar in message.messages(server.team_avatar) {
                let Some(entity) = avatar.uint32(server.team_entity) else {
                    continue;
                };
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
            for info in message.messages(server.appear_entity_list) {
                let Some(entity) = info.uint32(server.appear_entity_id) else {
                    continue;
                };
                if entity_type(entity) != ENTITY_AVATAR {
                    continue;
                }
                if let Some(sync) = info
                    .message(server.appear_ability_wrapper)
                    .and_then(|wrapper| wrapper.message(server.appear_sync_state))
                {
                    self.read_applied_abilities(entity, &sync, &server, name_hash);
                }
            }
        }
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

    fn on_single(&mut self, cmd_id: u16, message: &Message, events: &mut Vec<Event>) {
        let profile = &self.profile;
        if cmd_id == profile.skill_cast.cmd {
            let (caster, skill) = (profile.skill_cast.caster, profile.skill_cast.skill);
            if let (Some(entity), Some(skill)) = (message.uint32(caster), message.uint32(skill)) {
                if self.skills.entry(entity).or_default().insert(skill) {
                    self.revision += 1;
                }
                events.push(Event::Cast { entity, skill });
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
            if let Some(hit) = self.read_hit(message) {
                self.note_gadget_hit(&hit);
                events.push(Event::Hit(hit));
            }
        } else if cmd_id == profile.ability_invoke.cmd {
            if let Some(entry) = message.message(profile.ability_invoke.entry) {
                self.on_ability_invoke(&entry);
            }
        } else if let Some(&field) = profile.ability_invoke.lists.get(&cmd_id) {
            let entries: Vec<_> = message.messages(field).collect();
            for entry in entries {
                self.on_ability_invoke(&entry);
            }
        }
    }

    fn read_hit(&self, message: &Message) -> Option<Hit> {
        let invoke = &self.profile.combat_invoke;
        let result = &self.profile.attack_result;

        let entry = message.message(invoke.entry)?;
        if entry.varint(invoke.kind) != Some(invoke.being_hit) {
            return None;
        }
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

    fn on_ability_invoke(&mut self, entry: &Message) {
        let invoke = &self.profile.ability_invoke;
        if entry.varint(invoke.kind) != Some(invoke.add_ability) {
            return;
        }
        let Some(entity) = entry.uint32(invoke.entity) else {
            return;
        };
        let Some(added) = entry
            .message(invoke.data)
            .and_then(|data| data.message(invoke.added))
        else {
            return;
        };
        let name = added
            .message(invoke.added_name)
            .and_then(|name| name.uint32(invoke.name_hash));
        let (Some(name), Some(instance)) = (name, added.uint32(invoke.added_instance)) else {
            return;
        };

        self.record_ability(entity, instance, name);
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
    fn unique(&self, entity: u32) -> u64 {
        u64::from(self.session) << 32 | u64::from(entity)
    }

    /// An event of the current connection, with what the connection has said so far.
    pub fn seen(&self, event: &Event) -> Seen {
        match event {
            Event::Cast { entity, .. } => Seen {
                who: self.unique(*entity),
                origin: None,
                contributors: Vec::new(),
            },
            Event::Hit(hit) => Seen {
                who: self.unique(self.owner(hit.attacker)),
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

/// Commands as the 7.2 client sends them (data/rotation_profile.json), for tests.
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
            21893,
            [varint(13, entity.into()), varint(14, skill.into())].concat(),
        )
    }

    pub fn gadget(entity: u32, config: u32, owner: u32) -> (u16, Vec<u8>) {
        let body = [
            varint(7, entity.into()),
            varint(9, config.into()),
            varint(2, owner.into()),
        ];
        (3100, body.concat())
    }

    pub fn announce(entity: u32, instance: u32, ability: &str) -> (u16, Vec<u8>) {
        let added = [
            bytes(1, &varint(2, name_hash(ability).into())),
            varint(4, instance.into()),
        ]
        .concat();
        let entry = [
            varint(1, 13),
            bytes(2, &bytes(15, &added)),
            varint(7, entity.into()),
        ]
        .concat();
        (
            29899,
            [varint(2, entity.into()), bytes(12, &entry)].concat(),
        )
    }

    /// `SceneTeamUpdateNotify` (1144), with each avatar's `(entity, embryos, applied)`.
    pub fn team_update(
        avatars: &[(u32, &[(u32, &str)], &[(u32, &str)])],
    ) -> (u16, Vec<u8>) {
        let mut body = Vec::new();
        for &(entity, embryos, applied) in avatars {
            let mut avatar = varint(9, entity.into());
            if !embryos.is_empty() {
                let mut block = Vec::new();
                for &(id, name) in embryos {
                    let embryo = [varint(1, id.into()), fixed32(2, name_hash(name))].concat();
                    block.extend(bytes(1, &embryo));
                }
                avatar.extend(bytes(4, &block));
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
                avatar.extend(bytes(8, &sync));
            }
            body.extend(bytes(5, &avatar));
        }
        (1144, body)
    }

    /// `SceneEntityAppearNotify` (4469) for one entity and its `applied_abilities`.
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
        (4469, bytes(2, &info))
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
            varint(1, spec.attacker.into()),
            varint(2, spec.element),
            varint(4, spec.target.into()),
            float(14, spec.damage),
        ]
        .concat();
        if spec.crit {
            attack.extend(varint(7, 1));
        }
        if spec.reaction != 0 {
            attack.extend(varint(592, spec.reaction.into()));
            attack.extend(varint(1612, spec.reaction.into()));
        }
        if let Some((caster, instance, local_id)) = spec.ability {
            let identifier = [
                varint(14, caster.into()),
                varint(7, instance.into()),
                varint(8, local_id.into()),
            ];
            attack.extend(bytes(13, &identifier.concat()));
        }
        if let Some(event) = spec.anim_event {
            attack.extend(varint(155, name_hash(event).into()));
        }
        if !spec.contributors.is_empty() {
            let packed: Vec<u8> = spec
                .contributors
                .iter()
                .flat_map(|entity| varint_bytes((*entity).into()))
                .collect();
            attack.extend(bytes(636, &packed));
        }
        let entry = [varint(6, 1), bytes(8, &bytes(12, &attack))].concat();
        (5791, bytes(14, &entry))
    }

    /// Several commands batched the way the client sends its combat traffic.
    pub fn union(commands: &[(u16, Vec<u8>)]) -> (u16, Vec<u8>) {
        let body = commands
            .iter()
            .flat_map(|(cmd_id, body)| {
                bytes(12, &[varint(2, (*cmd_id).into()), bytes(14, body)].concat())
            })
            .collect();
        (24007, body)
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
        tracker.on_command(command.0, &command.1)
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
        tracker.on_server_command(24007, &[0x51, 0x9a, 0x30, 0x77, 0xff]);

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
}
