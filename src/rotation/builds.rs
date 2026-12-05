//! Party build snapshots for self-contained `gi-rotation` exports.
//!
//! Combines the full inventory/character snapshot from `PlayerData` (`AvatarDataNotify` +
//! `PlayerStoreNotify`) with live per-scene equipment and stats from `SceneTeamUpdateNotify`
//! (`1144`) and `SceneEntityAppearNotify` (`4469`), so mid-session artifact and weapon swaps
//! resolve accurately by permanent item `guid` without relogging.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use crate::good::{Substat, TalentLevel};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillSlot {
    Auto,
    Skill,
    Burst,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WeaponBuild {
    pub id: u32,
    pub level: u32,
    pub ascension: u32,
    pub refinement: u32,
}

/// Equipped artifact in GOOD v3 layout plus numeric `itemId` for set fallback.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportArtifact {
    pub set_key: String,
    pub slot_key: String,
    pub level: u32,
    pub rarity: u32,
    pub main_stat_key: String,
    pub lock: bool,
    pub substats: Vec<Substat>,
    pub total_rolls: u32,
    pub astral_mark: bool,
    pub elixir_crafted: bool,
    pub unactivated_substats: Vec<Substat>,
    pub item_id: u32,
}

#[derive(Clone, Debug)]
pub struct StoredAvatar {
    pub depot: u32,
    pub level: u32,
    pub ascension: u32,
    pub constellation: u32,
    pub talent: TalentLevel,
    pub equip_guids: Vec<u64>,
    pub is_trial: bool,
}

/// Inventory and character state copied from `PlayerData` on `PlayerStoreNotify` / `AvatarDataNotify`.
#[derive(Clone, Debug, Default)]
pub struct PlayerBuilds {
    pub avatars: HashMap<u32, StoredAvatar>,
    /// Permanent avatar `guid` -> `avatar_id`, for applying `AvatarEquipChangeNotify`.
    pub avatar_by_guid: HashMap<u64, u32>,
    pub weapons_by_guid: HashMap<u64, WeaponBuild>,
    pub artifacts_by_guid: HashMap<u64, ExportArtifact>,
    pub skill_types: HashMap<u32, SkillSlot>,
}

/// Live equipment change from `AvatarEquipChangeNotify` (`5724`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EquipChange {
    pub avatar_guid: u64,
    pub equip_guid: u64,
    /// `1..=5` = artifact slots (flower..circlet), `6` = weapon.
    pub equip_type: u32,
    pub weapon: Option<WeaponBuild>,
}

fn equip_slot_key(equip_type: u32) -> Option<&'static str> {
    match equip_type {
        1 => Some("flower"),
        2 => Some("plume"),
        3 => Some("sands"),
        4 => Some("goblet"),
        5 => Some("circlet"),
        _ => None,
    }
}

impl PlayerBuilds {
    /// Applies a live `AvatarEquipChangeNotify` weapon or artifact swap/unequip.
    pub fn apply_equip_change(&mut self, change: &EquipChange) {
        if let Some(weapon) = &change.weapon
            && change.equip_guid != 0
        {
            self.weapons_by_guid.insert(change.equip_guid, weapon.clone());
        }
        let Some(&avatar_id) = self.avatar_by_guid.get(&change.avatar_guid) else {
            return;
        };
        if change.equip_guid != 0 {
            for (&other_id, other) in &mut self.avatars {
                if other_id != avatar_id {
                    other.equip_guids.retain(|&guid| guid != change.equip_guid);
                }
            }
        }
        let Some(avatar) = self.avatars.get_mut(&avatar_id) else {
            return;
        };
        if change.equip_type == 6 {
            avatar
                .equip_guids
                .retain(|guid| !self.weapons_by_guid.contains_key(guid));
            if change.equip_guid != 0 {
                avatar.equip_guids.push(change.equip_guid);
            }
        } else if let Some(slot) = equip_slot_key(change.equip_type) {
            avatar.equip_guids.retain(|guid| {
                self.artifacts_by_guid
                    .get(guid)
                    .is_none_or(|art| art.slot_key != slot)
            });
            if change.equip_guid != 0 {
                avatar.equip_guids.push(change.equip_guid);
            }
        }
    }
}

/// Live character state read from `SceneTeamUpdateNotify` (`1144`) or `SceneEntityAppearNotify` (`4469`).
#[derive(Clone, Debug, PartialEq)]
pub struct LiveAvatar {
    pub entity: u64,
    pub uid: u32,
    pub avatar: u32,
    pub depot: u32,
    pub level: Option<u32>,
    pub constellation: u32,
    pub weapon: Option<WeaponBuild>,
    /// Live equipped artifact guids as reported by `SceneAvatarInfo.reliquary_list`.
    pub reliquary_guids: Vec<u64>,
    pub skill_levels: Vec<(u32, u32)>,
}

fn is_zero(v: &u32) -> bool {
    *v == 0
}

#[derive(Clone, Debug, Serialize)]
pub struct PartyMemberExport {
    pub avatar: u32,
    #[serde(skip_serializing_if = "is_zero")]
    pub depot: u32,
    pub level: u32,
    pub ascension: u32,
    pub constellation: u32,
    pub talent: TalentLevel,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weapon: Option<WeaponBuild>,
    pub artifacts: Vec<ExportArtifact>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EnemyExport {
    pub level: u32,
}

/// Minimum ascension required to reach a given character level.
pub fn min_ascension_for_level(level: u32) -> u32 {
    match level {
        0..=20 => 0,
        21..=40 => 1,
        41..=50 => 2,
        51..=60 => 3,
        61..=70 => 4,
        71..=80 => 5,
        _ => 6,
    }
}

/// Resolves the party's full builds (up to 4 slots) for a `gi-rotation` export.
///
/// - `recorded_entities`: `(session_unique_entity, Option<(avatar_id, depot_id)>)` in appearance order.
/// - `live_avatars`: live `SceneAvatarInfo` records keyed by session-unique entity id.
/// - `scene_team`: current connection's `SceneTeamUpdateNotify` entities in slot order.
/// - `player_builds`: full `PlayerData` snapshot (characters + inventory keyed by permanent `guid`).
pub fn resolve_party(
    recorded_entities: &[(u64, Option<(u32, u32)>)],
    live_avatars: &HashMap<u64, LiveAvatar>,
    scene_team: &[u64],
    player_builds: &PlayerBuilds,
) -> Vec<PartyMemberExport> {
    let scene_set: HashSet<u64> = scene_team.iter().copied().collect();

    // Determine if the recorded fight belongs to the current `SceneTeamUpdateNotify` party.
    // Filter by `player_uid` so co-op or shared lobby players in `1144` never leak into the party.
    let mut matched_uids: HashSet<u32> = HashSet::new();
    let mut all_recorded_in_scene = !recorded_entities.is_empty();
    for (entity, _) in recorded_entities {
        if scene_set.contains(entity)
            && let Some(live) = live_avatars.get(entity)
            && live.uid != 0
        {
            matched_uids.insert(live.uid);
        } else {
            all_recorded_in_scene = false;
        }
    }

    let mut ordered_slots: Vec<(Option<u64>, u32, u32)> = Vec::new();
    let mut seen_avatars: HashSet<u32> = HashSet::new();

    if all_recorded_in_scene && matched_uids.len() == 1 {
        let local_uid = *matched_uids.iter().next().unwrap();
        for &entity in scene_team {
            if ordered_slots.len() >= 4 {
                break;
            }
            if let Some(live) = live_avatars.get(&entity)
                && live.uid == local_uid
                && live.avatar != 0
                && seen_avatars.insert(live.avatar)
            {
                ordered_slots.push((Some(entity), live.avatar, live.depot));
            }
        }
    }

    // Add any recorded combat avatars not already included (covers Miliastra/local stages,
    // cross-connection recordings, or fights before a `1144` packet).
    for &(entity, identified) in recorded_entities {
        if ordered_slots.len() >= 4 {
            break;
        }
        let live = live_avatars.get(&entity);
        let (avatar, depot) = match (live, identified) {
            (Some(l), _) if l.avatar != 0 => (l.avatar, l.depot),
            (_, Some((av, dep))) if av != 0 => (av, dep),
            _ => continue,
        };
        if seen_avatars.insert(avatar) {
            ordered_slots.push((Some(entity), avatar, depot));
        }
    }

    let mut party = Vec::with_capacity(ordered_slots.len());
    for (entity_opt, avatar_id, depot_fallback) in ordered_slots {
        let live = entity_opt.and_then(|entity| live_avatars.get(&entity));
        let stored = player_builds.avatars.get(&avatar_id);

        if live.is_none() && stored.is_none() {
            continue;
        }

        let depot = live
            .map(|l| l.depot)
            .filter(|&d| d != 0)
            .or_else(|| stored.map(|s| s.depot).filter(|&d| d != 0))
            .unwrap_or(depot_fallback);

        let level = live
            .and_then(|l| l.level)
            .or_else(|| stored.map(|s| s.level))
            .unwrap_or(90);

        let min_asc = min_ascension_for_level(level);
        let ascension = stored
            .map(|s| s.ascension.max(min_asc))
            .unwrap_or(min_asc)
            .min(6);

        let constellation = live
            .map(|l| l.constellation)
            .or_else(|| stored.map(|s| s.constellation))
            .unwrap_or(0)
            .min(6);

        let mut talent = stored
            .map(|s| s.talent.clone())
            .unwrap_or(TalentLevel {
                auto: 1,
                skill: 1,
                burst: 1,
            });
        if let Some(live) = live {
            for &(skill_id, skill_level) in &live.skill_levels {
                if let Some(&slot) = player_builds.skill_types.get(&skill_id) {
                    match slot {
                        SkillSlot::Auto => talent.auto = skill_level,
                        SkillSlot::Skill => talent.skill = skill_level,
                        SkillSlot::Burst => talent.burst = skill_level,
                    }
                }
            }
        }

        let weapon = live.and_then(|l| l.weapon.clone()).or_else(|| {
            stored.and_then(|s| {
                s.equip_guids
                    .iter()
                    .find_map(|guid| player_builds.weapons_by_guid.get(guid).cloned())
            })
        });

        let artifacts = if let Some(live) = live {
            if !player_builds.artifacts_by_guid.is_empty() {
                live.reliquary_guids
                    .iter()
                    .filter_map(|guid| player_builds.artifacts_by_guid.get(guid).cloned())
                    .collect()
            } else {
                Vec::new()
            }
        } else if let Some(stored) = stored {
            stored
                .equip_guids
                .iter()
                .filter_map(|guid| player_builds.artifacts_by_guid.get(guid).cloned())
                .collect()
        } else {
            Vec::new()
        };

        party.push(PartyMemberExport {
            avatar: avatar_id,
            depot,
            level,
            ascension,
            constellation,
            talent,
            weapon,
            artifacts,
        });
    }

    party
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_artifact(item_id: u32, slot: &str, set: &str) -> ExportArtifact {
        ExportArtifact {
            set_key: set.to_string(),
            slot_key: slot.to_string(),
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
        }
    }

    #[test]
    fn resolves_mid_session_swapped_artifacts_and_non_hitting_4th_slot() {
        let mut builds = PlayerBuilds::default();
        builds
            .artifacts_by_guid
            .insert(1001, sample_artifact(46543, "flower", "LoginSet"));
        builds
            .artifacts_by_guid
            .insert(2002, sample_artifact(48543, "flower", "SwappedSet"));
        builds.weapons_by_guid.insert(
            3001,
            WeaponBuild {
                id: 11501,
                level: 90,
                ascension: 6,
                refinement: 1,
            },
        );
        builds.skill_types.insert(101, SkillSlot::Auto);
        builds.skill_types.insert(102, SkillSlot::Skill);
        builds.skill_types.insert(103, SkillSlot::Burst);

        // At login, avatar A had artifact 1001 and skill level 8.
        builds.avatars.insert(
            10000089,
            StoredAvatar {
                depot: 8901,
                level: 90,
                ascension: 6,
                constellation: 2,
                talent: TalentLevel {
                    auto: 1,
                    skill: 8,
                    burst: 10,
                },
                equip_guids: vec![3001, 1001],
                is_trial: false,
            },
        );
        // 4th member B never hit during the fight, only provides resonance.
        builds.avatars.insert(
            10000078,
            StoredAvatar {
                depot: 7801,
                level: 90,
                ascension: 6,
                constellation: 0,
                talent: TalentLevel {
                    auto: 9,
                    skill: 10,
                    burst: 10,
                },
                equip_guids: vec![],
                is_trial: false,
            },
        );

        let mut live = HashMap::new();
        // Mid-session: A swapped to artifact 2002, weapon 11511 R5, and upgraded skill to 10!
        live.insert(
            0x0800_0002,
            LiveAvatar {
                entity: 0x0800_0002,
                uid: 759325459,
                avatar: 10000089,
                depot: 8901,
                level: Some(95),
                constellation: 6,
                weapon: Some(WeaponBuild {
                    id: 11511,
                    level: 90,
                    ascension: 6,
                    refinement: 5,
                }),
                reliquary_guids: vec![2002],
                skill_levels: vec![(101, 1), (102, 10), (103, 10)],
            },
        );
        // B is in slot 2 of the same player's scene_team, never hit.
        live.insert(
            0x0800_0004,
            LiveAvatar {
                entity: 0x0800_0004,
                uid: 759325459,
                avatar: 10000078,
                depot: 7801,
                level: Some(90),
                constellation: 0,
                weapon: None,
                reliquary_guids: vec![],
                skill_levels: vec![],
            },
        );
        // Another co-op player in the same 1144 must be excluded.
        live.insert(
            0x0800_0099,
            LiveAvatar {
                entity: 0x0800_0099,
                uid: 999999999,
                avatar: 10000117,
                depot: 11701,
                level: Some(90),
                constellation: 0,
                weapon: None,
                reliquary_guids: vec![],
                skill_levels: vec![],
            },
        );

        let scene_team = vec![0x0800_0002, 0x0800_0004, 0x0800_0099];
        let recorded = vec![(0x0800_0002, Some((10000089, 8901)))];

        let party = resolve_party(&recorded, &live, &scene_team, &builds);
        assert_eq!(party.len(), 2);
        assert_eq!(party[0].avatar, 10000089);
        assert_eq!(party[0].level, 95);
        assert_eq!(party[0].constellation, 6);
        assert_eq!(party[0].talent.skill, 10);
        assert_eq!(party[0].weapon.as_ref().unwrap().id, 11511);
        assert_eq!(party[0].weapon.as_ref().unwrap().refinement, 5);
        assert_eq!(party[0].artifacts.len(), 1);
        assert_eq!(party[0].artifacts[0].set_key, "SwappedSet");
        // Non-hitting slot 2 member is included; co-op player is excluded.
        assert_eq!(party[1].avatar, 10000078);
    }

    #[test]
    fn falls_back_to_player_data_when_combat_entities_are_local() {
        let mut builds = PlayerBuilds::default();
        builds
            .artifacts_by_guid
            .insert(5001, sample_artifact(46543, "flower", "MiliastraSet"));
        builds.weapons_by_guid.insert(
            6001,
            WeaponBuild {
                id: 12516,
                level: 90,
                ascension: 6,
                refinement: 1,
            },
        );
        builds.avatars.insert(
            10000133,
            StoredAvatar {
                depot: 13301,
                level: 100,
                ascension: 6,
                constellation: 6,
                talent: TalentLevel {
                    auto: 1,
                    skill: 10,
                    burst: 9,
                },
                equip_guids: vec![6001, 5001],
                is_trial: false,
            },
        );

        // Stale lobby 1144 has different entities & avatars.
        let mut live = HashMap::new();
        live.insert(
            0x0801_5062,
            LiveAvatar {
                entity: 0x0801_5062,
                uid: 759325459,
                avatar: 10000117,
                depot: 11701,
                level: Some(90),
                constellation: 0,
                weapon: None,
                reliquary_guids: vec![],
                skill_levels: vec![],
            },
        );

        let scene_team = vec![0x0801_5062];
        let recorded = vec![(0x0800_0006, Some((10000133, 13301)))];

        let party = resolve_party(&recorded, &live, &scene_team, &builds);
        assert_eq!(party.len(), 1);
        assert_eq!(party[0].avatar, 10000133);
        assert_eq!(party[0].level, 100);
        assert_eq!(party[0].weapon.as_ref().unwrap().id, 12516);
        assert_eq!(party[0].artifacts.len(), 1);
        assert_eq!(party[0].artifacts[0].set_key, "MiliastraSet");
    }

    #[test]
    fn apply_equip_change_updates_weapons_and_artifact_slots_live() {
        let mut builds = PlayerBuilds::default();
        builds
            .artifacts_by_guid
            .insert(101, sample_artifact(46543, "flower", "OldFlower"));
        builds
            .artifacts_by_guid
            .insert(102, sample_artifact(46523, "plume", "KeepPlume"));
        builds
            .artifacts_by_guid
            .insert(103, sample_artifact(48543, "flower", "NewFlower"));
        builds.weapons_by_guid.insert(
            201,
            WeaponBuild {
                id: 11503,
                level: 90,
                ascension: 6,
                refinement: 1,
            },
        );
        builds.avatar_by_guid.insert(555, 10000089);
        builds.avatars.insert(
            10000089,
            StoredAvatar {
                depot: 8901,
                level: 95,
                ascension: 6,
                constellation: 6,
                talent: TalentLevel {
                    auto: 10,
                    skill: 10,
                    burst: 10,
                },
                equip_guids: vec![201, 101, 102],
                is_trial: false,
            },
        );

        // Weapon swap to Key of Khaj-Nisut R5 (new guid 202)
        builds.apply_equip_change(&EquipChange {
            avatar_guid: 555,
            equip_guid: 202,
            equip_type: 6,
            weapon: Some(WeaponBuild {
                id: 11511,
                level: 90,
                ascension: 6,
                refinement: 5,
            }),
        });
        // Flower swap 101 -> 103 (must keep plume 102!)
        builds.apply_equip_change(&EquipChange {
            avatar_guid: 555,
            equip_guid: 103,
            equip_type: 1,
            weapon: None,
        });
        // Plume unequip (equip_guid = 0)
        builds.apply_equip_change(&EquipChange {
            avatar_guid: 555,
            equip_guid: 0,
            equip_type: 2,
            weapon: None,
        });

        let party = resolve_party(
            &[(0x0800_0004, Some((10000089, 8901)))],
            &HashMap::new(),
            &[],
            &builds,
        );
        assert_eq!(party.len(), 1);
        assert_eq!(party[0].weapon.as_ref().unwrap().id, 11511);
        assert_eq!(party[0].weapon.as_ref().unwrap().refinement, 5);
        assert_eq!(party[0].artifacts.len(), 1);
        assert_eq!(party[0].artifacts[0].set_key, "NewFlower");
    }
}
