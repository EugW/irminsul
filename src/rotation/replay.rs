//! Replays a recorded capture through the path live packets take: stream repair, the sniffer,
//! the recorder. It is the check to run after a rebase or a new profile, on a capture whose
//! hits are known.
//!
//! The capture is a file of the raw frames as pktmon delivered them:
//!
//! ```text
//! magic  "GIRAW1\0\0"
//! record u64 ts_us | u16 component_id | u8 kind | u32 len | bytes     (little endian)
//! ```
//!
//! where `kind` is 1 for an Ethernet frame, 3 for a bare IP packet and 255 for a marker put in
//! while recording (its bytes are a note). With markers in the file, only what lies between
//! the first and the second is recorded, as if the recorder had been paused outside them.
//!
//! ```text
//! IRMINSUL_REPLAY_CAPTURE=fight.giraw IRMINSUL_REPLAY_EXPECTED=fight.gi-rotation.json \
//!     cargo test replay -- --ignored --nocapture
//! ```
//!
//! `IRMINSUL_REPLAY_EXPECTED` is a list of the hits the meter has to name the same way: a
//! version 1 `gi-rotation` file, which named its hits. Without it the replay only has to find
//! hits. `IRMINSUL_REPLAY_EXPORT` is a path to write the replay's recording to.

use std::collections::HashMap;
use std::fs;

use auto_artifactarium::{
    ConnectionPacket, GamePacket, GameSniffer, matches_avatar_packet, matches_item_packet,
};
use base64::prelude::*;
use serde_json::Value;

use super::frames::{self, Conditioner, Direction};
use super::meter::{Row, RowKind};
use super::recorder::Recorder;

const MAGIC: &[u8; 8] = b"GIRAW1\0\0";
const KIND_ETHERNET: u8 = 1;
const KIND_IP: u8 = 3;
const KIND_MARKER: u8 = 255;

struct Record<'a> {
    seconds: f64,
    kind: u8,
    bytes: &'a [u8],
}

fn records(file: &[u8]) -> Vec<Record<'_>> {
    assert_eq!(file.get(..8), Some(&MAGIC[..]), "not a raw capture");
    let mut rest = &file[8..];
    let mut records = Vec::new();
    // A capture cut off mid-record ends at the last whole one.
    while rest.len() >= 15 {
        let ts_us = u64::from_le_bytes(rest[..8].try_into().unwrap());
        let len = u32::from_le_bytes(rest[11..15].try_into().unwrap()) as usize;
        let Some(bytes) = rest.get(15..15 + len) else {
            break;
        };
        records.push(Record {
            seconds: ts_us as f64 / 1e6,
            kind: rest[10],
            bytes,
        });
        rest = &rest[15 + len..];
    }
    records
}

fn keys() -> HashMap<u16, Vec<u8>> {
    let keys: HashMap<u16, String> =
        serde_json::from_slice(include_bytes!("../../keys/gi.json")).unwrap();
    keys.into_iter()
        .map(|(id, key)| (id, BASE64_STANDARD.decode(key).unwrap()))
        .collect()
}

struct Replayed {
    /// The capture's events as the meter names them.
    rows: Vec<Row>,
    /// The capture's recording as the app would write it.
    export: String,
    /// Packets the capture missed: (sent, received).
    lost: (u64, u64),
    /// The most characters and items a packet of the server listed: what the app's other
    /// exports are made of, which the repaired stream has to carry as well.
    avatars: usize,
    items: usize,
}

fn replay(file: &[u8]) -> Replayed {
    use auto_artifactarium::GameCommand;
    use flate2::read::GzDecoder;

    use crate::player_data::PlayerData;

    let records = records(file);
    let mut sniffer = GameSniffer::new().set_initial_keys(keys());
    let mut conditioner = Conditioner::new();
    static DATABASE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/game_data.gz"));
    let db = anime_game_data::AnimeGameData::new_from_reader(GzDecoder::new(DATABASE)).unwrap();
    let mut player_data = PlayerData::new(db);
    let mut recorder = Recorder::new().unwrap();
    let (mut avatars, mut items) = (0, 0);

    let marked = records.iter().any(|record| record.kind == KIND_MARKER);
    recorder.set_recording(!marked);
    let mut markers = 0;

    for record in &records {
        let frame = match record.kind {
            KIND_ETHERNET => record.bytes.to_vec(),
            KIND_IP => frames::with_ethernet_header(record.bytes),
            KIND_MARKER => {
                markers += 1;
                recorder.set_recording(markers == 1);
                continue;
            }
            _ => continue,
        };

        for repaired in conditioner.push(&frame) {
            match sniffer.receive_packet(repaired.frame) {
                Some(GamePacket::Commands(commands)) => {
                    for command in commands {
                        let body = &command.proto_data[usize::from(command.header_len)..];
                        if repaired.direction == Direction::Sent {
                            recorder.on_command(command.command_id, body, record.seconds);
                        } else {
                            recorder.on_server_command(command.command_id, body, record.seconds);
                            let mut union_commands: Vec<GameCommand> = Vec::new();
                            if let Some(entries) = recorder.unpack_union(command.command_id, body) {
                                union_commands.extend(entries.into_iter().map(|(cmd_id, inner)| {
                                    GameCommand {
                                        command_id: cmd_id,
                                        header_len: 0,
                                        data_len: inner.len() as u32,
                                        proto_data: inner.to_vec(),
                                    }
                                }));
                            }
                            let mut builds_updated = false;
                            for candidate in
                                std::iter::once(&command).chain(union_commands.iter())
                            {
                                if let Some(listed) = matches_avatar_packet(candidate) {
                                    avatars = avatars.max(listed.len());
                                    player_data.process_characters(&listed);
                                    builds_updated = true;
                                } else if let Some(listed) = matches_item_packet(candidate) {
                                    items = items.max(listed.len());
                                    player_data.process_items(&listed);
                                    builds_updated = true;
                                }
                            }
                            if builds_updated {
                                recorder.set_player_builds(player_data.build_snapshot());
                            }
                        }
                    }
                }
                Some(GamePacket::Connection(ConnectionPacket::HandshakeRequested)) => {
                    recorder.new_connection();
                }
                _ => {}
            }
        }
    }

    Replayed {
        rows: recorder.rows().to_vec(),
        export: recorder.export(),
        lost: conditioner.lost_packets(),
        avatars,
        items,
    }
}

fn events<'a>(export: &'a Value, kind: &str) -> Vec<&'a Value> {
    export["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["type"] == kind)
        .collect()
}

#[test]
#[ignore = "needs a recorded capture: set IRMINSUL_REPLAY_CAPTURE"]
fn a_recorded_fight_replays_into_the_hits_known_for_it() {
    let capture = std::env::var("IRMINSUL_REPLAY_CAPTURE")
        .expect("IRMINSUL_REPLAY_CAPTURE: path of the raw capture to replay");
    let replayed = replay(&fs::read(&capture).unwrap());
    let lost = replayed.lost;

    let hits: Vec<&Row> = replayed
        .rows
        .iter()
        .filter(|row| row.kind == RowKind::Hit)
        .collect();
    let unresolved = hits.iter().filter(|hit| hit.unresolved.is_some()).count();
    println!(
        "{} hits ({unresolved} unexplained), {} casts; the capture missed {} sent and {} received packets",
        hits.len(),
        replayed.rows.len() - hits.len(),
        lost.0,
        lost.1
    );
    println!(
        "the server listed {} characters and {} items",
        replayed.avatars, replayed.items
    );
    assert!(!hits.is_empty(), "no hits were read from the capture");
    // A capture decrypts only from the connection's start, where the server lists both.
    assert!(
        replayed.avatars > 0 && replayed.items > 0,
        "the characters or the items did not come through"
    );

    // The recording has every event, and says nothing the game did not.
    let export: Value = serde_json::from_str(&replayed.export).unwrap();
    assert_eq!(export["version"], 3);
    assert_eq!(events(&export, "hit").len(), hits.len());
    if let Ok(path) = std::env::var("IRMINSUL_REPLAY_EXPORT") {
        fs::write(path, &replayed.export).unwrap();
    }

    let Ok(expected) = std::env::var("IRMINSUL_REPLAY_EXPECTED") else {
        return;
    };
    let expected: Value = serde_json::from_str(&fs::read_to_string(expected).unwrap()).unwrap();

    let mut team: Vec<u64> = replayed
        .rows
        .iter()
        .map(|row| u64::from(row.avatar))
        .filter(|avatar| *avatar != 0)
        .collect();
    team.sort_unstable();
    team.dedup();
    let mut expected_team: Vec<u64> = expected["team"]
        .as_array()
        .unwrap()
        .iter()
        .map(|member| member["avatar"].as_u64().unwrap())
        .collect();
    expected_team.sort_unstable();
    assert_eq!(team, expected_team, "team");

    let casts: Vec<(u64, u64)> = replayed
        .rows
        .iter()
        .filter(|row| row.kind == RowKind::Cast)
        .map(|row| (u64::from(row.avatar), u64::from(row.skill)))
        .collect();
    let expected_casts: Vec<(u64, u64)> = events(&expected, "cast")
        .iter()
        .map(|cast| {
            (
                cast["avatar"].as_u64().unwrap(),
                cast["skill"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(casts, expected_casts, "casts");

    let expected_hits = events(&expected, "hit");
    assert_eq!(hits.len(), expected_hits.len(), "number of hits");
    let start = replayed.rows.first().map_or(0.0, |row| row.t);
    for (index, (hit, expected)) in hits.iter().zip(&expected_hits).enumerate() {
        let strings = |value: &Value| -> Vec<String> {
            let items = value.as_array().into_iter().flatten();
            items
                .map(|item| item.as_str().unwrap().to_owned())
                .collect()
        };
        let numbers = |value: &Value| -> Vec<u64> {
            let items = value.as_array().into_iter().flatten();
            items.map(|item| item.as_u64().unwrap()).collect()
        };
        let context = format!("hit {index}:\n{hit:?}\n{expected}");

        assert_eq!(
            u64::from(hit.avatar),
            expected["avatar"],
            "avatar of {context}"
        );
        assert_eq!(
            hit.talents,
            strings(&expected["talents"]),
            "talents of {context}"
        );
        assert_eq!(hit.crit, expected["crit"], "crit of {context}");
        assert_eq!(hit.element, expected["element"], "element of {context}");
        assert_eq!(
            hit.tag.as_deref(),
            expected["tag"].as_str(),
            "tag of {context}"
        );
        let contributors: Vec<u64> = hit.contributors.iter().map(|id| u64::from(*id)).collect();
        assert_eq!(
            contributors,
            numbers(&expected["contributors"]),
            "contributors of {context}"
        );
        for (name, got, want, tolerance) in [
            (
                "damage",
                f64::from(hit.damage),
                expected["damage"].as_f64().unwrap(),
                0.11,
            ),
            ("t", hit.t - start, expected["t"].as_f64().unwrap(), 0.05),
        ] {
            assert!(
                (got - want).abs() <= tolerance,
                "{name} is {got}, expected {want}, in {context}"
            );
        }
    }
}

/// Replays a `packet_log` directory (written by `monitor::log_command`) through `Recorder`.
///
/// These logs omit handshakes. For consecutive fights known to share a connection,
/// set `IRMINSUL_REPLAY_SINGLE_CONNECTION=1` to retain the warm tracker across
/// inventory refreshes before `IRMINSUL_REPLAY_RECORD_FROM`, as the live monitor does.
#[test]
#[ignore = "needs a packet_log directory: set IRMINSUL_REPLAY_PACKET_LOG"]
fn a_packet_log_replays_into_a_v3_recording() {
    use auto_artifactarium::GameCommand;
    use flate2::read::GzDecoder;

    use super::wire::Message;
    use crate::player_data::PlayerData;

    let dir = std::env::var("IRMINSUL_REPLAY_PACKET_LOG")
        .expect("IRMINSUL_REPLAY_PACKET_LOG: directory of logged command .bin files");
    let prefix = std::env::var("IRMINSUL_REPLAY_PREFIX").unwrap_or_default();
    let record_from = std::env::var("IRMINSUL_REPLAY_RECORD_FROM").unwrap_or_default();
    let record_to = std::env::var("IRMINSUL_REPLAY_RECORD_TO").unwrap_or_default();
    let single_connection = std::env::var("IRMINSUL_REPLAY_SINGLE_CONNECTION").as_deref() == Ok("1");

    let mut entries: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with(&prefix) && name.ends_with(".bin")
        })
        .collect();
    entries.sort_by_key(|entry| entry.file_name());

    static DATABASE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/game_data.gz"));
    let db = anime_game_data::AnimeGameData::new_from_reader(GzDecoder::new(DATABASE)).unwrap();
    let mut player_data = PlayerData::new(db);
    let mut recorder = Recorder::new().unwrap();
    if !record_from.is_empty() {
        recorder.set_recording(false);
    }

    for entry in entries {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some((ts_part, cmd_part)) = name.strip_suffix(".bin").and_then(|s| s.rsplit_once('-'))
        else {
            continue;
        };
        let Ok(cmd_id) = cmd_part.parse::<u16>() else {
            continue;
        };
        if ts_part.len() < 19 {
            continue;
        }
        if !record_from.is_empty()
            && ts_part >= record_from.as_str()
            && !recorder.is_recording()
            && (record_to.is_empty() || ts_part <= record_to.as_str())
        {
            recorder.set_recording(true);
        }
        if !record_to.is_empty() && ts_part > record_to.as_str() {
            break;
        }

        let hh: f64 = ts_part[11..13].parse().unwrap_or(0.0);
        let mm: f64 = ts_part[14..16].parse().unwrap_or(0.0);
        let ss: f64 = ts_part[17..].parse().unwrap_or(0.0);
        let t = hh * 3600.0 + mm * 60.0 + ss;

        let raw = fs::read(entry.path()).unwrap();
        let make_cmd = |id: u16, data: Vec<u8>| GameCommand {
            command_id: id,
            header_len: 0,
            data_len: data.len() as u32,
            proto_data: data,
        };
        let top_cmd = make_cmd(cmd_id, raw.clone());
        let mut builds_updated = false;
        if let Some(items) = matches_item_packet(&top_cmd) {
            // An inventory refresh is only a proxy for a missing handshake. In particular
            // it can also occur after changing teams without leaving the connection.
            if !single_connection && !recorder.is_recording() {
                recorder.new_connection();
            }
            player_data.process_items(&items);
            builds_updated = true;
        } else if let Some(avatars) = matches_avatar_packet(&top_cmd) {
            player_data.process_characters(&avatars);
            builds_updated = true;
        }

        // `log_command` writes PacketHead + body concatenated; both directions share the
        // PacketHead layout (varint field 3 + ms timestamp field 6), so strip it first.
        let body = if raw.first() == Some(&0x18) {
            [9usize, 10, 11, 12, 8]
                .into_iter()
                .find(|&h| {
                    h <= raw.len()
                        && Message::parse(&raw[..h]).is_some_and(|head| {
                            head.varint(3).is_some()
                                && head.varint(6).is_some_and(|ms| ms > 1_700_000_000_000)
                        })
                        && Message::parse(&raw[h..]).is_some()
                })
                .map(|h| &raw[h..])
        } else {
            None
        }
        .or_else(|| {
            (0..=raw.len().min(16))
                .find(|&h| {
                    (h == 0 || Message::parse(&raw[..h]).is_some())
                        && Message::parse(&raw[h..]).is_some()
                })
                .map(|h| &raw[h..])
        });
        let Some(body) = body else {
            if builds_updated {
                recorder.set_player_builds(player_data.build_snapshot());
            }
            continue;
        };
        let mut has_server_inner = false;
        let is_server_cmd = |id: u16| matches!(id, 6295 | 23648 | 29234);
        if let Some(inner_list) = recorder.unpack_union(cmd_id, body) {
            for (inner_id, inner_body) in inner_list {
                if is_server_cmd(inner_id) {
                    has_server_inner = true;
                }
                let inner_cmd = make_cmd(inner_id, inner_body.to_vec());
                if let Some(items) = matches_item_packet(&inner_cmd) {
                    player_data.process_items(&items);
                    builds_updated = true;
                } else if let Some(avatars) = matches_avatar_packet(&inner_cmd) {
                    player_data.process_characters(&avatars);
                    builds_updated = true;
                }
            }
        }
        if builds_updated {
            recorder.set_player_builds(player_data.build_snapshot());
        }
        if is_server_cmd(cmd_id) || has_server_inner {
            recorder.on_server_command(cmd_id, body, t);
        }
        if !is_server_cmd(cmd_id) {
            recorder.on_command(cmd_id, body, t);
        }
    }

    let exported = recorder.export();
    let export: Value = serde_json::from_str(&exported).unwrap();
    assert_eq!(export["version"], 3);
    println!(
        "exported v3: {} avatars, {} party, enemy={:?}, {} hits, {} casts, {} switches, {} mods, {} gfvs, initial={}",
        export["avatars"].as_array().map_or(0, Vec::len),
        export["party"].as_array().map_or(0, Vec::len),
        export.get("enemy"),
        events(&export, "hit").len(),
        events(&export, "cast").len(),
        events(&export, "switch").len(),
        events(&export, "mod").len(),
        events(&export, "gfv").len(),
        export.get("initial").is_some(),
    );
    if let Ok(path) = std::env::var("IRMINSUL_REPLAY_EXPORT") {
        fs::write(path, &exported).unwrap();
    }
}
