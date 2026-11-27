//! The data the meter depends on: the layout of the game's traffic (`rotation_profile.json`)
//! and the names of hits (`hit_table.json.gz`).
//!
//! Both change with the game and get corrected between its versions. A copy is built in; a
//! newer one is fetched from this fork's repository when the app starts and kept for the next
//! start. So a wrong name, or a new game version, does not take a new build.
//!
//! `data/manifest.json` says which data is newer and that its files belong together;
//! `data/manifest.py` writes it. To publish data: change the files in `data/`, run the script,
//! and push to the branch `BASE_URL` names.

use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use super::profile::Profile;
use super::table::HitTable;

/// Where the data is published.
const BASE_URL: &str = "https://raw.githubusercontent.com/EugW/irminsul/main/data/";

const MANIFEST: &str = "manifest.json";
const PROFILE: &str = "rotation_profile.json";
const TABLE: &str = "hit_table.json.gz";

const BUILT_IN_MANIFEST: &[u8] = include_bytes!("../../data/manifest.json");
const BUILT_IN_PROFILE: &[u8] = include_bytes!("../../data/rotation_profile.json");
const BUILT_IN_TABLE: &[u8] = include_bytes!("../../data/hit_table.json.gz");

#[derive(Debug, Deserialize)]
struct Manifest {
    /// Grows with every change of a file.
    serial: u64,
    /// File name -> CRC-32 of its bytes.
    files: HashMap<String, u32>,
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(bytes);
    crc.sum()
}

pub struct Data {
    pub serial: u64,
    pub profile: Profile,
    pub table: HitTable,
}

impl Data {
    /// Reads the files of one publication, and makes sure they are of the same one: files
    /// fetched one after another can be of two.
    fn parse(manifest: &[u8], profile: &[u8], table: &[u8]) -> Result<Self> {
        let manifest: Manifest =
            serde_json::from_slice(manifest).context("the manifest cannot be read")?;
        for (name, bytes) in [(PROFILE, profile), (TABLE, table)] {
            ensure!(
                manifest.files.get(name) == Some(&crc32(bytes)),
                "{name} is not the file the manifest lists"
            );
        }
        Ok(Self {
            serial: manifest.serial,
            profile: Profile::from_json(profile)?,
            table: HitTable::from_gz(table)?,
        })
    }

    /// The data the app was built with.
    pub fn built_in() -> Result<Self> {
        Self::parse(BUILT_IN_MANIFEST, BUILT_IN_PROFILE, BUILT_IN_TABLE)
            .context("the built-in data is not whole: run data/manifest.py")
    }

    fn stored(dir: &Path) -> Result<Self> {
        Self::parse(
            &fs::read(dir.join(MANIFEST))?,
            &fs::read(dir.join(PROFILE))?,
            &fs::read(dir.join(TABLE))?,
        )
    }

    /// The newest data at hand: what was fetched before, unless the build has newer.
    pub fn at_hand() -> Result<Self> {
        let built_in = Self::built_in()?;
        let stored = store_dir().and_then(|dir| Self::stored(&dir).ok());
        Ok(newest(built_in, stored))
    }
}

fn newest(built_in: Data, stored: Option<Data>) -> Data {
    match stored {
        Some(stored) if stored.serial > built_in.serial => stored,
        _ => built_in,
    }
}

fn store_dir() -> Option<PathBuf> {
    Some(eframe::storage_dir(crate::APP_ID)?.join("meter_data"))
}

/// Keeps fetched files for the next start. The manifest goes last: files without it, or with
/// an older one, do not pass for a publication.
fn store(dir: &Path, manifest: &[u8], profile: &[u8], table: &[u8]) -> Result<()> {
    fs::create_dir_all(dir)?;
    let _ = fs::remove_file(dir.join(MANIFEST));
    fs::write(dir.join(PROFILE), profile)?;
    fs::write(dir.join(TABLE), table)?;
    fs::write(dir.join(MANIFEST), manifest)?;
    Ok(())
}

/// Gets the published data if it is newer than `serial`, and keeps it in `dir`. `get` fetches
/// a file of the publication by name.
async fn fetch_newer<F, Fut>(serial: u64, dir: Option<&Path>, get: F) -> Result<Option<Data>>
where
    F: Fn(&'static str) -> Fut,
    Fut: Future<Output = Result<Vec<u8>>>,
{
    let manifest = get(MANIFEST).await?;
    let published: Manifest =
        serde_json::from_slice(&manifest).context("the manifest cannot be read")?;
    if published.serial <= serial {
        return Ok(None);
    }

    let profile = get(PROFILE).await?;
    let table = get(TABLE).await?;
    let data = Data::parse(&manifest, &profile, &table)?;
    if let Some(dir) = dir
        && let Err(e) = store(dir, &manifest, &profile, &table)
    {
        // It is used all the same, and fetched again next time.
        tracing::warn!("the fetched meter data could not be kept in {dir:?}: {e}");
    }
    Ok(Some(data))
}

/// Looks for newer data where it is published, and gives it to the recorder. The app works
/// without: whatever goes wrong is only logged.
pub async fn update() {
    let Some(serial) = super::recorder()
        .as_ref()
        .map(|recorder| recorder.data_serial())
    else {
        return;
    };
    let client = match reqwest::Client::builder()
        .gzip(true)
        .timeout(Duration::from_secs(30))
        .build()
    {
        Ok(client) => client,
        Err(e) => return tracing::warn!("the meter's data was not looked for: {e}"),
    };
    let get = |name: &'static str| {
        let request = client
            .get(format!("{BASE_URL}{name}"))
            .header(reqwest::header::USER_AGENT, "irminsul");
        async move {
            let response = request.send().await?.error_for_status()?;
            Ok(response.bytes().await?.to_vec())
        }
    };

    match fetch_newer(serial, store_dir().as_deref(), get).await {
        Ok(Some(data)) => {
            tracing::info!("the meter's data is now {} (was {serial})", data.serial);
            if let Some(recorder) = super::recorder().as_mut() {
                recorder.set_data(data);
            }
        }
        Ok(None) => tracing::info!("the meter's data {serial} is the newest published"),
        Err(e) => tracing::warn!("the meter's data {serial} was not updated: {e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use futures::executor::block_on;

    use super::*;

    /// A manifest of the built-in files, as a later publication of them.
    fn manifest(serial: u64) -> Vec<u8> {
        format!(
            r#"{{"serial": {serial}, "files": {{"{PROFILE}": {}, "{TABLE}": {}}}}}"#,
            crc32(BUILT_IN_PROFILE),
            crc32(BUILT_IN_TABLE)
        )
        .into_bytes()
    }

    /// A publication, and the names of the files asked of it.
    fn published<'a>(
        manifest: Vec<u8>,
        asked: &'a RefCell<Vec<&'static str>>,
    ) -> impl Fn(&'static str) -> std::future::Ready<Result<Vec<u8>>> + 'a {
        move |name| {
            asked.borrow_mut().push(name);
            std::future::ready(Ok(match name {
                MANIFEST => manifest.clone(),
                PROFILE => BUILT_IN_PROFILE.to_vec(),
                _ => BUILT_IN_TABLE.to_vec(),
            }))
        }
    }

    #[test]
    fn the_built_in_data_is_whole() {
        // Fails when a file in data/ was changed and data/manifest.py was not run.
        let data = Data::built_in().unwrap();
        assert!(data.serial > 0);
        assert_eq!(data.profile.game, "7.2");
    }

    #[test]
    fn files_of_two_publications_are_not_taken_for_one() {
        let other = Data::parse(&manifest(5), b"{}", BUILT_IN_TABLE);
        assert!(other.is_err());
        assert!(Data::parse(b"not a manifest", BUILT_IN_PROFILE, BUILT_IN_TABLE).is_err());
        assert_eq!(
            Data::parse(&manifest(5), BUILT_IN_PROFILE, BUILT_IN_TABLE)
                .unwrap()
                .serial,
            5
        );
    }

    #[test]
    fn newer_published_data_is_fetched_and_kept_for_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let asked = RefCell::new(Vec::new());

        let fetched = block_on(fetch_newer(
            7,
            Some(dir.path()),
            published(manifest(8), &asked),
        ));
        assert_eq!(fetched.unwrap().unwrap().serial, 8);
        assert_eq!(*asked.borrow(), [MANIFEST, PROFILE, TABLE]);
        assert_eq!(Data::stored(dir.path()).unwrap().serial, 8);
    }

    #[test]
    fn data_that_is_not_newer_is_not_fetched() {
        let dir = tempfile::tempdir().unwrap();
        for serial in [7, 6] {
            let asked = RefCell::new(Vec::new());
            let fetched = block_on(fetch_newer(
                7,
                Some(dir.path()),
                published(manifest(serial), &asked),
            ));
            assert!(fetched.unwrap().is_none());
            // Only the manifest, which is small.
            assert_eq!(*asked.borrow(), [MANIFEST]);
        }
        assert!(Data::stored(dir.path()).is_err());
    }

    #[test]
    fn a_publication_caught_halfway_is_neither_used_nor_kept() {
        let dir = tempfile::tempdir().unwrap();
        // The manifest is already the new one, a file still the old: its checksum differs.
        let stale = format!(r#"{{"serial": 9, "files": {{"{PROFILE}": 1, "{TABLE}": 2}}}}"#);
        let asked = RefCell::new(Vec::new());

        let fetched = block_on(fetch_newer(
            7,
            Some(dir.path()),
            published(stale.into_bytes(), &asked),
        ));
        assert!(fetched.is_err());
        assert!(Data::stored(dir.path()).is_err());
    }

    #[test]
    fn what_was_fetched_before_is_used_unless_the_build_has_newer() {
        let data = |serial| Data::parse(&manifest(serial), BUILT_IN_PROFILE, BUILT_IN_TABLE);
        let pick = |built_in, stored: Option<u64>| {
            newest(
                data(built_in).unwrap(),
                stored.map(|serial| data(serial).unwrap()),
            )
            .serial
        };

        assert_eq!(pick(3, None), 3);
        assert_eq!(pick(3, Some(5)), 5);
        // An app updated since: its own data is the newer.
        assert_eq!(pick(6, Some(5)), 6);
        assert_eq!(pick(5, Some(5)), 5);
    }

    #[test]
    fn files_kept_without_their_manifest_are_not_a_publication() {
        let dir = tempfile::tempdir().unwrap();
        store(dir.path(), &manifest(4), BUILT_IN_PROFILE, BUILT_IN_TABLE).unwrap();
        assert_eq!(Data::stored(dir.path()).unwrap().serial, 4);

        // Cut off while keeping a newer one: the new files are there, the manifest is not.
        fs::remove_file(dir.path().join(MANIFEST)).unwrap();
        assert!(Data::stored(dir.path()).is_err());
    }
}
