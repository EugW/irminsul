//! Names the events of a fight and adds them up: the damage meter.
//!
//! This is for the person watching. It calls things by the names the hit table has for them,
//! and where the table does not know a hit it still counts it, under the best name there is:
//! the kind of attack the game says it is, or just the character. So a gap in the table costs
//! a name, never a number.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use super::events::{AvatarFacts, Event, Origin, Scene, Seen};
use super::table::{Attack, HitTable};

/// Gadget types whose abilities turned out not to be numbered from 1 are tried up to here.
const MAX_GADGET_SHIFT: usize = 2;

/// A fight is over when nothing has hit for this long, in seconds.
pub const FIGHT_GAP: f64 = 10.0;

/// What players call the damage of a reaction, by the game's attack tag for it.
fn reaction_name(tag: &str) -> Option<&'static str> {
    Some(match tag {
        "StarSwirlWindDamage_Reaction" => "Stellar Swirl",
        "StarSwirl_Ice_Burst_01" => "Stellar Swirl vortex (level 1)",
        "StarSwirl_Ice_Burst_02" => "Stellar Swirl vortex (level 2)",
        "BurningDamage" => "Burning",
        "ExplodeDamage" => "Overloaded",
        "ShockDamage" => "Electro-Charged",
        "SuperconductorDamage" => "Superconduct",
        "Swirl_FireDamage" => "Swirl (Pyro)",
        "Swirl_ElectricDamage" => "Swirl (Electro)",
        "Swirl_WaterDamage" => "Swirl (Hydro)",
        "Swirl_IceDamage" => "Swirl (Cryo)",
        "FrozenBrokenDamage" => "Shatter",
        "MoonCrystallizeWaterDamage" => "Lunar-Crystallize",
        _ => return None,
    })
}

/// The kind of attack a hit is, as the game's attack tag tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    Normal,
    Charged,
    Plunge,
    Skill,
    Burst,
    Reaction,
    Other,
}

impl Category {
    fn of(attack: &Attack) -> Self {
        let mut tags = attack.tags.iter().chain(&attack.tag);
        if tags.any(|tag| reaction_name(tag).is_some()) {
            return Category::Reaction;
        }
        match attack.tag.as_deref().unwrap_or("") {
            tag if tag.starts_with("NormalAttack") => Category::Normal,
            tag if tag.starts_with("ExtraAttack") => Category::Charged,
            tag if tag.starts_with("FallingAttack") => Category::Plunge,
            tag if tag.starts_with("Elemental_Art") => Category::Skill,
            tag if tag.starts_with("Elemental_Burst") => Category::Burst,
            // The damage of the reactions that talents deal: Stellar-Conduct, Lunar-Charged.
            tag if tag.starts_with("Star") || tag.starts_with("Moon") => Category::Reaction,
            _ => Category::Other,
        }
    }

    /// What to call a hit of which nothing more is known.
    pub fn title(self) -> Option<&'static str> {
        Some(match self {
            Category::Normal => "Normal Attack",
            Category::Charged => "Charged Attack",
            Category::Plunge => "Plunging Attack",
            Category::Skill => "Elemental Skill",
            Category::Burst => "Elemental Burst",
            Category::Reaction => "Reaction",
            Category::Other => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RowKind {
    Cast,
    Hit,
}

/// One event, named.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// Seconds, on the clock the commands were given with.
    pub t: f64,
    pub kind: RowKind,
    /// The character's id in the game and its skill depot; 0 while it is not known.
    pub avatar: u32,
    pub depot: u32,
    pub character: String,
    /// What the hit is, in the game's words.
    pub what: String,
    pub category: Category,
    pub damage: f32,
    pub crit: bool,
    pub element: &'static str,
    /// The talent parameters that scale the hit, e.g. `s2.p1`.
    pub talents: Vec<String>,
    /// The character whose talents those are, when another character dealt the hit; 0 when
    /// they are the hitting character's own.
    pub talents_of: u32,
    pub tag: Option<String>,
    /// The attack's further tags, which tell apart hits that share a tag.
    pub tags: Vec<String>,
    /// For damage the team deals together: the characters it is computed from.
    pub contributors: Vec<u32>,
    /// For a cast: the skill's id.
    pub skill: u32,
    /// For a hit the hit table does not explain: what it said about itself.
    pub unresolved: Option<String>,
}

/// Which character an avatar entity is: (avatar id, skill depot id).
///
/// A skill belongs to one character and settles it. Without one, the abilities the entity
/// announced tell: most of a character's are its alone, and since another character's talent
/// can add one of its own to the entity, it is the character most of them belong to.
pub fn identify(table: &HitTable, facts: &AvatarFacts) -> Option<(u32, u32)> {
    if let Some(caster) = facts
        .skills
        .iter()
        .find_map(|skill| table.caster_of(*skill))
    {
        return Some(caster);
    }

    let mut owners: HashMap<(u32, u32), usize> = HashMap::new();
    for owner in facts
        .abilities
        .iter()
        .filter_map(|ability| table.owner_of(*ability))
    {
        *owners.entry(owner).or_default() += 1;
    }
    // The lower id on a tie, so that the answer is always the same.
    owners
        .into_iter()
        .max_by_key(|(owner, count)| (*count, std::cmp::Reverse(*owner)))
        .map(|(owner, _)| owner)
}

/// The names of one connection's events.
pub struct Names<'a> {
    table: &'a HitTable,
    /// Avatar entity -> (avatar id, skill depot id).
    avatars: HashMap<u64, (u32, u32)>,
    /// Gadget id -> how far its abilities' numbers run ahead of its config's list.
    shifts: HashMap<u32, usize>,
}

impl<'a> Names<'a> {
    /// `gadget_hits` are the (ability number, position) pairs the hits of each gadget type
    /// named. Nothing in a gadget's config says what its abilities are numbered from, so it is
    /// the smallest shift for which every hit of the type points at an attack.
    pub fn new(
        table: &'a HitTable,
        avatars: &[AvatarFacts],
        gadget_hits: &HashMap<u32, HashSet<(u32, u32)>>,
    ) -> Self {
        let shifts = gadget_hits
            .iter()
            .map(|(&gadget, observed)| {
                let fits = |shift: &usize| {
                    observed.iter().all(|&(instance, local)| {
                        gadget_attack(table, gadget, *shift, instance, local).is_some()
                    })
                };
                (gadget, (0..=MAX_GADGET_SHIFT).find(fits).unwrap_or(0))
            })
            .collect();

        Self {
            table,
            avatars: avatars
                .iter()
                .filter_map(|facts| Some((facts.entity, identify(table, facts)?)))
                .collect(),
            shifts,
        }
    }

    fn attack(&self, origin: Option<&Origin>, avatar: Option<u32>) -> Option<&'a Attack> {
        match *origin? {
            Origin::Ability { ability, local } => self.table.ability_attack(ability, local),
            Origin::Gadget {
                gadget,
                instance,
                local,
            } => {
                let shift = self.shifts.get(&gadget).copied().unwrap_or(0);
                gadget_attack(self.table, gadget, shift, instance, local)
            }
            Origin::Scene {
                scene,
                instance,
                local,
            } => {
                let ability = match scene {
                    Scene::Elements => self.table.element_ability(instance),
                    Scene::Level => self.table.level_ability(instance),
                }?;
                self.table.ability_attack(ability, local)
            }
            Origin::Anim { anim } => self.table.anim_attack(avatar?, anim),
            Origin::Other { .. } => None,
        }
    }

    fn character(&self, avatar: Option<u32>) -> String {
        avatar
            .and_then(|avatar| self.table.avatar_name(avatar))
            .unwrap_or("Unknown")
            .to_owned()
    }

    pub fn row(&self, t: f64, event: &Event, seen: &Seen) -> Row {
        let hit = match event {
            Event::Cast { skill, .. } => {
                let known = self
                    .avatars
                    .get(&seen.who)
                    .copied()
                    .or(self.table.caster_of(*skill));
                return Row {
                    t,
                    kind: RowKind::Cast,
                    avatar: known.map_or(0, |known| known.0),
                    depot: known.map_or(0, |known| known.1),
                    character: self.character(known.map(|known| known.0)),
                    what: format!("cast skill {skill}"),
                    category: Category::Other,
                    damage: 0.0,
                    crit: false,
                    element: "",
                    talents: Vec::new(),
                    talents_of: 0,
                    tag: None,
                    tags: Vec::new(),
                    contributors: Vec::new(),
                    skill: *skill,
                    unresolved: None,
                };
            }
            Event::Hit(hit) => hit,
        };

        let known = self.avatars.get(&seen.who).copied();
        let avatar = known.map(|known| known.0);
        let attack = self.attack(seen.origin.as_ref(), avatar);
        // A talent of one character can make another attack: the hit is the attacker's, the
        // talent that scales it is not.
        let talents_of = attack
            .filter(|attack| !attack.talents.is_empty() && !attack.avatars.is_empty())
            .filter(|attack| avatar.is_none_or(|avatar| !attack.avatars.contains(&avatar)))
            .map(|attack| attack.avatars[0]);

        let category = attack.map_or(Category::Other, Category::of);
        let mut what = match attack {
            Some(attack) => match attack.talents.first() {
                Some(talent) => {
                    let label = talents_of
                        .or(avatar)
                        .and_then(|of| self.table.label(of, talent))
                        .unwrap_or_else(|| talent.clone());
                    match talents_of.and_then(|of| self.table.avatar_name(of)) {
                        Some(name) => format!("{name}: {label}"),
                        None => label,
                    }
                }
                // No talent is known to scale it: the reaction it is, or else the kind of
                // attack the game says it is. The further tags are the more exact ones.
                None => attack
                    .tags
                    .iter()
                    .chain(&attack.tag)
                    .find_map(|tag| reaction_name(tag))
                    .or(category.title())
                    .map(str::to_owned)
                    .or_else(|| attack.tag.clone())
                    .unwrap_or_else(|| "Attack".to_owned()),
            },
            None => "Unknown hit".to_owned(),
        };
        if !seen.contributors.is_empty() {
            what.push_str(" (team)");
        }

        // What the ground does is nobody's: burning grass, electrified water.
        let of_the_level = matches!(
            seen.origin,
            Some(Origin::Scene {
                scene: Scene::Level,
                ..
            })
        );

        Row {
            t,
            kind: RowKind::Hit,
            avatar: avatar.unwrap_or(0),
            depot: known.map_or(0, |known| known.1),
            character: if avatar.is_none() && of_the_level {
                "Environment".to_owned()
            } else {
                self.character(avatar)
            },
            what,
            category,
            damage: hit.damage,
            crit: hit.crit,
            element: hit.element_name(),
            talents: attack
                .map(|attack| attack.talents.clone())
                .unwrap_or_default(),
            talents_of: talents_of.unwrap_or(0),
            tag: attack.and_then(|attack| attack.tag.clone()),
            tags: attack.map(|attack| attack.tags.clone()).unwrap_or_default(),
            contributors: seen
                .contributors
                .iter()
                .map(|entity| self.avatars.get(entity).map_or(0, |known| known.0))
                .collect(),
            skill: 0,
            unresolved: attack.is_none().then(|| match &seen.origin {
                Some(origin) => origin.describe(),
                None => "no source".to_owned(),
            }),
        }
    }
}

fn gadget_attack(
    table: &HitTable,
    gadget: u32,
    shift: usize,
    instance: u32,
    local: u32,
) -> Option<&Attack> {
    let listed = table.gadget_abilities(gadget);
    let index = (instance as usize).checked_sub(1 + shift)?;
    table.ability_attack(*listed.get(index)?, local)
}

/// One kind of hit of a character.
#[derive(Clone, Debug, PartialEq)]
pub struct SkillTotal {
    pub what: String,
    pub hits: usize,
    pub crits: usize,
    pub damage: f64,
    pub max: f32,
}

/// A character's share of a fight.
#[derive(Clone, Debug, PartialEq)]
pub struct CharacterTotal {
    pub character: String,
    pub hits: usize,
    pub crits: usize,
    pub damage: f64,
    /// Its kinds of hits, the most damage first.
    pub skills: Vec<SkillTotal>,
}

/// The hits of some rows added up.
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    /// From the first hit to the last.
    pub seconds: f64,
    pub hits: usize,
    pub damage: f64,
    /// The most damage first.
    pub characters: Vec<CharacterTotal>,
}

impl Summary {
    pub fn of(rows: &[Row]) -> Self {
        let mut characters: Vec<CharacterTotal> = Vec::new();
        let (mut first, mut last) = (None, 0.0);

        for row in rows.iter().filter(|row| row.kind == RowKind::Hit) {
            first.get_or_insert(row.t);
            last = row.t;

            let index = characters
                .iter()
                .position(|total| total.character == row.character)
                .unwrap_or_else(|| {
                    characters.push(CharacterTotal {
                        character: row.character.clone(),
                        hits: 0,
                        crits: 0,
                        damage: 0.0,
                        skills: Vec::new(),
                    });
                    characters.len() - 1
                });
            let character = &mut characters[index];
            character.hits += 1;
            character.crits += usize::from(row.crit);
            character.damage += f64::from(row.damage);

            let index = character
                .skills
                .iter()
                .position(|skill| skill.what == row.what)
                .unwrap_or_else(|| {
                    character.skills.push(SkillTotal {
                        what: row.what.clone(),
                        hits: 0,
                        crits: 0,
                        damage: 0.0,
                        max: 0.0,
                    });
                    character.skills.len() - 1
                });
            let skill = &mut character.skills[index];
            skill.hits += 1;
            skill.crits += usize::from(row.crit);
            skill.damage += f64::from(row.damage);
            skill.max = skill.max.max(row.damage);
        }

        characters.sort_by(|a, b| b.damage.total_cmp(&a.damage));
        for character in &mut characters {
            character
                .skills
                .sort_by(|a, b| b.damage.total_cmp(&a.damage));
        }
        Self {
            seconds: last - first.unwrap_or(last),
            hits: characters.iter().map(|total| total.hits).sum(),
            damage: characters.iter().map(|total| total.damage).sum(),
            characters,
        }
    }

    /// Damage per second. A single hit, or hits within a second, count as a second's worth.
    pub fn dps(&self) -> f64 {
        self.damage / self.seconds.max(1.0)
    }
}

/// The rows split into fights: a fight is over when nothing has hit for `FIGHT_GAP`. What is
/// cast before a fight's first hit belongs to that fight.
pub fn fights(rows: &[Row]) -> Vec<Range<usize>> {
    let mut fights: Vec<Range<usize>> = Vec::new();
    let mut last_hit: Option<f64> = None;

    for (index, row) in rows.iter().enumerate() {
        if row.kind != RowKind::Hit {
            continue;
        }
        match (fights.last_mut(), last_hit) {
            (Some(fight), Some(last)) if row.t - last <= FIGHT_GAP => fight.end = index + 1,
            (previous, _) => {
                let start = previous.map_or(0, |fight| fight.end);
                fights.push(start..index + 1);
            }
        }
        last_hit = Some(row.t);
    }
    // What is cast after the last hit is the last fight's too.
    if let Some(fight) = fights.last_mut() {
        fight.end = rows.len();
    }
    fights
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(t: f64, kind: RowKind, character: &str, what: &str, damage: f32, crit: bool) -> Row {
        Row {
            t,
            kind,
            avatar: 0,
            depot: 0,
            character: character.to_owned(),
            what: what.to_owned(),
            category: Category::Other,
            damage,
            crit,
            element: "",
            talents: Vec::new(),
            talents_of: 0,
            tag: None,
            tags: Vec::new(),
            contributors: Vec::new(),
            skill: 0,
            unresolved: None,
        }
    }

    fn hit(t: f64, character: &str, what: &str, damage: f32, crit: bool) -> Row {
        row(t, RowKind::Hit, character, what, damage, crit)
    }

    fn cast(t: f64) -> Row {
        row(t, RowKind::Cast, "A", "cast", 0.0, false)
    }

    #[test]
    fn a_summary_ranks_characters_and_their_kinds_of_hits_by_damage() {
        let rows = [
            cast(0.0),
            hit(1.0, "A", "Skill", 100.0, false),
            hit(2.0, "B", "Burst", 900.0, true),
            hit(3.0, "A", "Normal", 300.0, true),
            hit(5.0, "A", "Skill", 150.0, true),
        ];
        let summary = Summary::of(&rows);

        assert_eq!(
            (summary.hits, summary.damage, summary.seconds),
            (4, 1450.0, 4.0)
        );
        assert_eq!(summary.dps(), 362.5);
        let names: Vec<&str> = summary
            .characters
            .iter()
            .map(|total| total.character.as_str())
            .collect();
        assert_eq!(names, ["B", "A"]);

        let a = &summary.characters[1];
        assert_eq!((a.hits, a.crits, a.damage), (3, 2, 550.0));
        assert_eq!(
            a.skills,
            [
                SkillTotal {
                    what: "Normal".to_owned(),
                    hits: 1,
                    crits: 1,
                    damage: 300.0,
                    max: 300.0
                },
                SkillTotal {
                    what: "Skill".to_owned(),
                    hits: 2,
                    crits: 1,
                    damage: 250.0,
                    max: 150.0
                },
            ]
        );
    }

    #[test]
    fn nothing_and_a_single_hit_have_a_summary_too() {
        let empty = Summary::of(&[cast(0.0)]);
        assert_eq!((empty.hits, empty.damage, empty.dps()), (0, 0.0, 0.0));

        // One hit has no duration: it is not an infinite rate.
        let one = Summary::of(&[hit(7.0, "A", "Skill", 500.0, false)]);
        assert_eq!((one.seconds, one.dps()), (0.0, 500.0));
    }

    #[test]
    fn a_fight_ends_when_nothing_has_hit_for_a_while() {
        let rows = [
            cast(0.0),
            hit(1.0, "A", "Skill", 1.0, false),
            hit(1.0 + FIGHT_GAP, "A", "Skill", 1.0, false),
            cast(12.0),
            // Cast before the next fight's first hit: that fight's.
            cast(40.0),
            hit(41.0, "A", "Skill", 1.0, false),
            cast(42.0),
        ];
        assert_eq!(fights(&rows), [0..3, 3..7]);
        assert!(fights(&[cast(0.0)]).is_empty());
    }
}
