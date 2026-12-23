//! Where the recorder's commands are in the current game version.
//!
//! Command ids and the field numbers of these messages are reshuffled with every game version,
//! and no dump carries them: they are found by recording a fight and looking for the messages by
//! shape and by known values. So they are data (`data/rotation_profile.json`), replaced when the
//! game updates, like the dispatch keys; a newer profile is fetched when the app starts (see
//! `data`).
//!
//! Enum values (the kinds of invoke) have stayed the same since at least 2.8.

use std::collections::HashMap;

use anyhow::{Context, Result};
use serde::Deserialize;

/// The client batches its combat traffic: one command (UnionCmdNotify) holding a repeated
/// {command id, serialized command} pair. Everything below arrives inside it, or on its own.
#[derive(Clone, Debug, Deserialize)]
pub struct Union {
    pub cmd: u16,
    pub entry: u32,
    pub cmd_id: u32,
    pub body: u32,
}

/// The character used a skill (EvtDoSkillSuccNotify).
#[derive(Clone, Debug, Deserialize)]
pub struct SkillCast {
    pub cmd: u16,
    pub caster: u32,
    pub skill: u32,
}

/// The client created a summon or projectile (EvtCreateGadgetNotify).
#[derive(Clone, Debug, Deserialize)]
pub struct GadgetCreate {
    pub cmd: u16,
    pub entity: u32,
    pub config: u32,
    pub owner: u32,
}

/// One combat event; a hit is the `being_hit` kind, its data an EvtBeingHitInfo.
/// `animator_state` on an avatar entity signals the player's own on-field character in client traffic.
#[derive(Clone, Debug, Deserialize)]
pub struct CombatInvoke {
    pub cmd: u16,
    pub entry: u32,
    pub kind: u32,
    pub data: u32,
    pub being_hit: u64,
    pub attack_result: u32,
    #[serde(default)]
    pub animator_state: u64,
    #[serde(default)]
    pub animator_entity: u32,
}

#[derive(Clone, Debug, Deserialize)]
pub struct AttackResult {
    pub attacker: u32,
    pub element: u32,
    pub target: u32,
    pub crit: u32,
    pub ability: u32,
    pub damage: u32,
    pub anim_event_hash: u32,
    /// Amplifying or additive reaction on this hit (Vaporize, Melt, Aggravate, Spread).
    #[serde(default)]
    pub amplify_reaction: u32,
    #[serde(default)]
    pub addhurt_reaction: u32,
    /// Packed entity ids, only on reaction damage the team deals together.
    pub contributors: u32,
}

/// AbilityIdentifier, inside an AttackResult: which action of which ability made the hit.
#[derive(Clone, Debug, Deserialize)]
pub struct Ability {
    pub caster: u32,
    pub instance: u32,
    pub local_id: u32,
}

/// Ability invokes reach the server singly (`cmd`) and as lists inside other commands
/// (`lists`: command id -> the field holding the entries). The `add_ability` kind announces an
/// ability of an entity: its name's hash and the instance number hits will name it by.
/// `mod_change`, `gfv_set`, and `gfv_clear` carry modifier lifecycle and GlobalValue updates.
#[derive(Clone, Debug, Deserialize)]
pub struct AbilityInvoke {
    pub cmd: u16,
    pub entry: u32,
    pub lists: HashMap<u16, u32>,
    /// Full client ability initialization and its owning entity, when known.
    #[serde(default)]
    pub init_cmd: u16,
    #[serde(default)]
    pub init_entity: u32,
    pub kind: u32,
    pub data: u32,
    #[serde(default)]
    pub head: u32,
    pub entity: u32,
    pub add_ability: u64,
    pub added: u32,
    pub added_name: u32,
    pub added_instance: u32,
    pub name_hash: u32,
    #[serde(default)]
    pub mod_change: u64,
    #[serde(default)]
    pub mod_action: u32,
    #[serde(default)]
    pub mod_remove: u64,
    #[serde(default)]
    pub mod_parent: u32,
    /// Element application on a target. Leave the game's IDs for the reader to interpret.
    #[serde(default)]
    pub element_apply: u64,
    #[serde(default)]
    pub element_source: u32,
    #[serde(default)]
    pub element_incoming: u32,
    #[serde(default)]
    pub element_existing: u32,
    #[serde(default)]
    pub element_reaction: u32,
    #[serde(default)]
    pub mod_local: u32,
    #[serde(default)]
    pub head_mod_local: u32,
    #[serde(default)]
    pub head_caster: u32,
    #[serde(default)]
    pub head_inst_mod: u32,
    #[serde(default)]
    pub head_inst_ab: u32,
    #[serde(default)]
    pub gfv_set: u64,
    #[serde(default)]
    pub gfv_clear: u64,
    #[serde(default)]
    pub gfv_key: u32,
    #[serde(default)]
    pub gfv_val: u32,
}

/// Server to client commands that list an avatar's abilities when the client does not announce
/// them itself (for instance, when re-entering a warm session): `SceneTeamUpdateNotify` (all
/// party avatars) and `SceneEntityAppearNotify` (an avatar appearing on field).
#[derive(Clone, Debug, Deserialize)]
pub struct ServerAbilities {
    pub team_cmd: u16,
    pub team_avatar: u32,
    pub team_entity: u32,
    #[serde(default)]
    pub team_on_scene: u32,
    #[serde(default)]
    pub team_entity_info: u32,
    pub control_block: u32,
    pub embryo: u32,
    pub embryo_id: u32,
    pub embryo_hash: u32,
    pub sync_state: u32,
    pub appear_cmd: u16,
    #[serde(default)]
    pub appear_vision: u32,
    #[serde(default)]
    pub vision_replace: u64,
    pub appear_entity_list: u32,
    pub appear_entity_id: u32,
    #[serde(default)]
    pub entity_props: u32,
    #[serde(default)]
    pub entity_avatar: u32,
    pub appear_ability_wrapper: u32,
    pub appear_sync_state: u32,
    pub applied_ability: u32,
    pub applied_name: u32,
    pub applied_instance: u32,
    #[serde(default)]
    pub equip_change_cmd: u16,
    #[serde(default)]
    pub equip_avatar_guid: u32,
    #[serde(default)]
    pub equip_item_guid: u32,
    #[serde(default)]
    pub equip_type: u32,
    #[serde(default)]
    pub equip_weapon: u32,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Profile {
    /// The game version the numbers were found in.
    pub game: String,
    pub union: Union,
    pub skill_cast: SkillCast,
    pub gadget_create: GadgetCreate,
    pub combat_invoke: CombatInvoke,
    pub attack_result: AttackResult,
    pub ability: Ability,
    pub ability_invoke: AbilityInvoke,
    #[serde(default)]
    pub server_abilities: Option<ServerAbilities>,
}

impl Profile {
    pub fn from_json(json: &[u8]) -> Result<Self> {
        serde_json::from_slice(json).context("the profile of the game's traffic cannot be read")
    }

    /// The profile the app is built with.
    #[cfg(test)]
    pub fn load() -> Result<Self> {
        Self::from_json(include_bytes!("../../data/rotation_profile.json"))
    }
}
