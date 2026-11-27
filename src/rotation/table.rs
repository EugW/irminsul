//! The hit table: which talent parameter scales each attack of the game.
//!
//! A hit on the wire names its source only by numbers. This table, generated from the game data
//! (`bin/import/hit_table.py` of the calculator this recorder exports to), turns them into the
//! talent parameters that scale the hit, `s2.p1` being the first parameter of the elemental
//! skill. It is embedded compressed (`data/hit_table.json.gz`) and replaced when the game
//! updates.

use std::collections::HashMap;
use std::io::Read;

use anyhow::{Context, Result};
use flate2::read::GzDecoder;
use serde::Deserialize;

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Attack {
    /// The game's attack tag, e.g. `Elemental_Art`.
    #[serde(default)]
    pub tag: Option<String>,
    /// The attack's further tags. They tell apart hits that share a tag: the first burst of
    /// a vortex from its second.
    #[serde(default)]
    pub tags: Vec<String>,
    /// The talent parameters that scale the hit; none for damage no talent scales.
    #[serde(default)]
    pub talents: Vec<String>,
    /// The characters whose talents those are. A hit is not always dealt by the character
    /// whose talent scales it: a constellation of one can make the others attack.
    #[serde(default)]
    pub avatars: Vec<u32>,
}

#[derive(Debug, Deserialize)]
pub struct Avatar {
    pub name: String,
    /// Talent parameter -> what the game calls it in the talent's details, and passive or
    /// constellation block (`a1`, `c4`) -> the talent's name.
    #[serde(default)]
    labels: HashMap<String, String>,
    /// Hash of an animation event's name -> the normal, charged or plunging attack it is.
    #[serde(default)]
    anim: HashMap<u32, Attack>,
    /// Attack tag -> the talent parameters the character's own abilities scale its attacks of
    /// that tag by.
    #[serde(default)]
    tags: HashMap<String, Vec<String>>,
}

#[derive(Debug, Deserialize)]
pub struct HitTable {
    /// Revision of the game data the table was generated from.
    pub revision: String,
    avatars: HashMap<u32, Avatar>,
    /// Skill id -> (avatar id, skill depot id).
    skills: HashMap<u32, (u32, u32)>,
    /// Hash of an ability's name -> local id -> attack.
    abilities: HashMap<u32, HashMap<u32, Attack>>,
    /// Gadget id -> hashes of its abilities, in the order they are instanced.
    gadgets: HashMap<u32, Vec<u32>>,
    /// Hash of an ability only one character has -> (avatar id, skill depot id).
    #[serde(default)]
    owners: HashMap<u32, (u32, u32)>,
    #[serde(default)]
    scene: Scene,
}

/// The abilities every scene has itself, as hashes of their names in the order they are
/// instanced, from 1. The entities that have them announce none.
#[derive(Debug, Default, Deserialize)]
struct Scene {
    /// Of the entity that deals the reactions of elements: Overloaded, Swirl and the like.
    #[serde(default)]
    elements: Vec<u32>,
    /// Of the level entity, which deals what the ground does: burning grass, electrified water.
    #[serde(default)]
    level: Vec<u32>,
}

fn instanced(abilities: &[u32], instance: u32) -> Option<u32> {
    abilities.get((instance as usize).checked_sub(1)?).copied()
}

impl HitTable {
    /// The table as it is published: gzipped JSON.
    pub fn from_gz(packed: &[u8]) -> Result<Self> {
        let mut json = String::new();
        GzDecoder::new(packed)
            .read_to_string(&mut json)
            .context("the hit table cannot be unpacked")?;
        Self::from_json(&json)
    }

    /// The table the app is built with.
    #[cfg(test)]
    pub fn load() -> Result<Self> {
        Self::from_gz(include_bytes!("../../data/hit_table.json.gz"))
    }

    pub fn from_json(json: &str) -> Result<Self> {
        serde_json::from_str(json).context("the hit table cannot be read")
    }

    pub fn avatar_name(&self, avatar: u32) -> Option<&str> {
        self.avatars.get(&avatar).map(|avatar| avatar.name.as_str())
    }

    /// What the game calls a talent parameter of a character, e.g. "1-Hit DMG". The values of
    /// a passive or a constellation have no lines of their own in the game: those are called
    /// by the talent, with the parameter to tell them apart.
    pub fn label(&self, avatar: u32, talent: &str) -> Option<String> {
        let labels = &self.avatars.get(&avatar)?.labels;
        if let Some(label) = labels.get(talent) {
            return Some(label.clone());
        }
        let (block, _) = talent.split_once('.')?;
        labels.get(block).map(|name| format!("{name} ({talent})"))
    }

    /// Who casts a skill: (avatar id, skill depot id).
    pub fn caster_of(&self, skill: u32) -> Option<(u32, u32)> {
        self.skills.get(&skill).copied()
    }

    /// Whose ability this is, when only one character has it.
    pub fn owner_of(&self, ability: u32) -> Option<(u32, u32)> {
        self.owners.get(&ability).copied()
    }

    pub fn anim_attack(&self, avatar: u32, event: u32) -> Option<&Attack> {
        self.avatars.get(&avatar)?.anim.get(&event)
    }

    /// The talent parameters that scale an attack which states no multiplier of its own,
    /// when `avatar` deals it. Such an attack says 100%, or nothing, and one of the
    /// character's abilities gives its tag the multiplier: the normal attacks of the older
    /// characters, a character's blades. Of the more exact tag first.
    pub fn tag_talents(&self, avatar: u32, attack: &Attack) -> &[String] {
        let Some(given) = self.avatars.get(&avatar).map(|avatar| &avatar.tags) else {
            return &[];
        };
        attack
            .tags
            .iter()
            .chain(&attack.tag)
            .find_map(|tag| given.get(tag))
            .map_or(&[], Vec::as_slice)
    }

    pub fn ability_attack(&self, ability: u32, local_id: u32) -> Option<&Attack> {
        self.abilities.get(&ability)?.get(&local_id)
    }

    pub fn gadget_abilities(&self, config: u32) -> &[u32] {
        self.gadgets.get(&config).map_or(&[], Vec::as_slice)
    }

    /// An ability of the entity that deals the reactions of elements, by its instance number.
    pub fn element_ability(&self, instance: u32) -> Option<u32> {
        instanced(&self.scene.elements, instance)
    }

    /// An ability of the level entity, by its instance number.
    pub fn level_ability(&self, instance: u32) -> Option<u32> {
        instanced(&self.scene.level, instance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_embedded_table_loads_and_knows_a_hit() {
        let table = HitTable::load().unwrap();

        // Zibai's "Spirit Steed's Stride 1-Hit DMG", as recorded in 7.2: the ability
        // Avatar_Zibai_ElementalArt_Extra, local id 35371.
        let zibai = 10000126;
        assert_eq!(table.avatar_name(zibai), Some("Zibai"));
        assert_eq!(
            table.caster_of(11262).map(|(avatar, _)| avatar),
            Some(zibai)
        );

        let ability = name_hash("Avatar_Zibai_ElementalArt_Extra");
        let attack = table.ability_attack(ability, 35371).unwrap();
        assert_eq!(attack.talents, ["s2.p1"]);
        assert_eq!(
            table.label(zibai, "s2.p1").as_deref(),
            Some("Spirit Steed's Stride 1-Hit DMG")
        );
        assert_eq!(
            table.owner_of(ability).map(|(avatar, _)| avatar),
            Some(zibai)
        );

        // Her first normal attack, by its animation event.
        let attack = table.anim_attack(zibai, name_hash("ATK01")).unwrap();
        assert_eq!(attack.talents, ["s1.p1"]);
    }

    #[test]
    fn a_constellation_hit_is_known_with_whose_talent_scales_it() {
        let table = HitTable::load().unwrap();

        // Odette's 4th constellation, as recorded in 7.2: the hit is in one of the queues of
        // a mixin of Avatar_Odette_Constellation_4.
        let odette = 10000150;
        let ability = name_hash("Avatar_Odette_Constellation_4");
        let attack = table.ability_attack(ability, 10485788).unwrap();
        assert_eq!(attack.talents, ["c4.p1"]);
        assert_eq!(attack.avatars, [odette]);
        assert_eq!(attack.tag.as_deref(), Some("StarSuperconductorIceDamage"));

        // The game has no line for the value: the hit is called by the constellation.
        assert_eq!(
            table.label(odette, "c4.p1").as_deref(),
            Some("C4 \"Up, Up the Long, Delirious, Burning Blue\" (c4.p1)")
        );
        assert_eq!(table.label(odette, "c9.p1"), None);
    }

    #[test]
    fn what_a_scene_deals_itself_is_known_by_instance_number() {
        let table = HitTable::load().unwrap();

        // Overloaded, as recorded in 7.2: the 14th ability of the entity that deals reactions.
        let explode = table.element_ability(14).unwrap();
        assert_eq!(explode, name_hash("ElementAbility_Explode"));
        let attack = table.ability_attack(explode, 65539).unwrap();
        assert_eq!(attack.tag.as_deref(), Some("ExplodeDamage"));
        assert!(attack.talents.is_empty());

        // The shock of electrified water: the level entity's 1st ability, in a mixin itself.
        let tiles = table.level_ability(1).unwrap();
        assert_eq!(tiles, name_hash("ElementAbility_BurningTileAttackManager"));
        let attack = table.ability_attack(tiles, 10).unwrap();
        assert_eq!(attack.tag.as_deref(), Some("ShockDamage"));

        assert_eq!(table.element_ability(0), None);
        assert_eq!(table.element_ability(1000), None);
    }

    #[test]
    fn an_attack_that_states_no_multiplier_is_scaled_by_what_its_character_gives_its_tag() {
        let table = HitTable::load().unwrap();
        let (vesna, kaeya, zibai) = (10000143, 10000015, 10000126);

        // Vesna's skill, as in 7.2: her attacks state 100% and another ability of hers gives
        // the attacks of a tag their multiplier.
        let ability = name_hash("Avatar_Girl_Sword_Vesna_AniEvent_Attack");
        let attack = table.ability_attack(ability, 33059).unwrap();
        assert_eq!(attack.tag.as_deref(), Some("StarSwirlWindDamage"));
        assert_eq!(attack.tags, ["Vesna_Elemental_Art_C_Sword_Star"]);
        assert!(attack.talents.is_empty());
        assert_eq!(table.tag_talents(vesna, attack), ["s2.p7", "a1.p3"]);
        // Dealt by someone whose abilities give the tag nothing, it is scaled by nothing.
        assert!(table.tag_talents(zibai, attack).is_empty());

        // Kaeya's first normal attack: its animation event has a number of its own, his
        // damage handler names its tag, which every character's first attack has.
        let attack = table.anim_attack(kaeya, name_hash("ATK01")).unwrap();
        assert!(attack.talents.is_empty());
        assert_eq!(table.tag_talents(kaeya, attack), ["s1.p1"]);
        assert_eq!(
            table.label(10000143, "s2.p7").as_deref(),
            Some("Windborne Sword Lv. 3 Spirit Blade Stellar Swirl DMG")
        );

        // The two bursts of a Stellar Swirl vortex share a tag.
        let vortex = name_hash("ElementAbility_StarSwirl_Ice_Gadget");
        let first = table.ability_attack(vortex, 98323).unwrap();
        let second = table.ability_attack(vortex, 360467).unwrap();
        assert_eq!(first.tag, second.tag);
        assert_eq!(first.tags, ["StarSwirl_Ice_Burst_01"]);
        assert_eq!(second.tags, ["StarSwirl_Ice_Burst_02"]);
    }

    /// The game's hash of an ability or animation event name.
    fn name_hash(name: &str) -> u32 {
        name.bytes().fold(0u32, |hash, byte| {
            u32::from(byte).wrapping_add(hash.wrapping_mul(131))
        })
    }
}
