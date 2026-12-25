use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};
use savesync_core::api;
use savesync_core::time::UnixMillis;
use serde::{Deserialize, Serialize};

use crate::db::{self, meta_keys};

pub const DEFAULT_KEEP_DAILY: u32 = 7;
pub const DEFAULT_KEEP_WEEKLY: u32 = 8;
pub const MAX_KEEP_LAST: u32 = 1000;
pub const MAX_KEEP_DAILY: u32 = 366;
pub const MAX_KEEP_WEEKLY: u32 = 520;

pub const PRE_RESTORE_KEEP_DAYS: i64 = 365;
pub const PRE_RESTORE_KEEP_PER_DEVICE: usize = 10;

const DAY_MS: i64 = 86_400_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    pub keep_last: u32,
    pub keep_daily: u32,
    pub keep_weekly: u32,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            keep_last: api::DEFAULT_KEEP_LAST,
            keep_daily: DEFAULT_KEEP_DAILY,
            keep_weekly: DEFAULT_KEEP_WEEKLY,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub id: String,
    pub seq: u64,
    pub created_at_ms: i64,
    pub pinned: bool,
    pub conflict: bool,
    pub conflict_with: Option<String>,
    pub pre_restore: bool,
    pub device_id: String,
}

/// Jours UTC ; semaines du lundi au dimanche. Une date future (horloge reculée) compte pour aujourd'hui.
/// Les fichiers mis de côté (`pre_restore`) survivent un an quelle que soit la politique : la copie locale de
/// l'appareil peut disparaître avec lui, le serveur garde alors le seul exemplaire. Limitées aux plus récentes
/// de chaque appareil : une rafale de mises de côté ne doit pas pouvoir remplir le disque pour un an.
pub fn victims(
    versions: &[Version],
    head: Option<&str>,
    needs_review: bool,
    policy: Policy,
    now: UnixMillis,
) -> Vec<String> {
    let today = now.0.div_euclid(DAY_MS);
    let this_week = week_of(today);
    let mut keep: HashSet<&str> = HashSet::new();
    keep.extend(head);
    let mut by_seq: Vec<&Version> = versions.iter().collect();
    by_seq.sort_by_key(|v| std::cmp::Reverse(v.seq));
    keep.extend(
        by_seq
            .iter()
            .take(policy.keep_last.max(1) as usize)
            .map(|v| v.id.as_str()),
    );
    let mut daily: BTreeMap<i64, &Version> = BTreeMap::new();
    let mut weekly: BTreeMap<i64, &Version> = BTreeMap::new();
    let mut set_aside_per_device: HashMap<&str, usize> = HashMap::new();
    for version in &by_seq {
        if version.pinned {
            keep.insert(&version.id);
        }
        if version.pre_restore {
            let count = set_aside_per_device.entry(&version.device_id).or_default();
            *count += 1;
            if *count <= PRE_RESTORE_KEEP_PER_DEVICE && now.0 - version.created_at_ms < PRE_RESTORE_KEEP_DAYS * DAY_MS {
                keep.insert(&version.id);
            }
        }
        if needs_review && version.conflict {
            keep.insert(&version.id);
            keep.extend(version.conflict_with.as_deref());
        }
        let day = version.created_at_ms.div_euclid(DAY_MS).min(today);
        if today - day < i64::from(policy.keep_daily) {
            daily.entry(day).or_insert(version);
        }
        let week = week_of(day);
        if this_week - week < i64::from(policy.keep_weekly) {
            weekly.entry(week).or_insert(version);
        }
    }
    keep.extend(daily.values().map(|v| v.id.as_str()));
    keep.extend(weekly.values().map(|v| v.id.as_str()));
    by_seq
        .into_iter()
        .filter(|v| !keep.contains(v.id.as_str()))
        .map(|v| v.id.clone())
        .collect()
}

/// Le 1er janvier 1970 est un jeudi : le lundi précédent est le jour -3.
fn week_of(day: i64) -> i64 {
    (day + 3).div_euclid(7)
}

pub fn global_policy(conn: &Connection) -> rusqlite::Result<Policy> {
    let read = |key: &str, default: u32, min: u32, max: u32| -> rusqlite::Result<u32> {
        Ok(db::get_meta(conn, key)?
            .and_then(|text| text.parse().ok())
            .filter(|n| (min..=max).contains(n))
            .unwrap_or(default))
    };
    Ok(Policy {
        keep_last: read(meta_keys::DEFAULT_KEEP_LAST, api::DEFAULT_KEEP_LAST, 1, MAX_KEEP_LAST)?,
        keep_daily: read(meta_keys::KEEP_DAILY, DEFAULT_KEEP_DAILY, 0, MAX_KEEP_DAILY)?,
        keep_weekly: read(meta_keys::KEEP_WEEKLY, DEFAULT_KEEP_WEEKLY, 0, MAX_KEEP_WEEKLY)?,
    })
}

pub fn set_global_policy(conn: &Connection, policy: Policy) -> rusqlite::Result<()> {
    db::set_meta(conn, meta_keys::DEFAULT_KEEP_LAST, &policy.keep_last.to_string())?;
    db::set_meta(conn, meta_keys::KEEP_DAILY, &policy.keep_daily.to_string())?;
    db::set_meta(conn, meta_keys::KEEP_WEEKLY, &policy.keep_weekly.to_string())
}

pub fn apply(conn: &Connection, game_id: i64, now: UnixMillis) -> rusqlite::Result<usize> {
    apply_with(conn, game_id, now, false)
}

/// Moins d'un jour : corbeille plutôt qu'effacement, une rafale d'envois ne doit pas pouvoir effacer la journée.
pub fn apply_after_upload(conn: &Connection, game_id: i64, now: UnixMillis) -> rusqlite::Result<usize> {
    apply_with(conn, game_id, now, true)
}

fn apply_with(conn: &Connection, game_id: i64, now: UnixMillis, trash_recent: bool) -> rusqlite::Result<usize> {
    let Some((head, needs_review, keep_last)) = conn
        .query_row(
            "SELECT head_snapshot_id, needs_review, keep_last FROM games WHERE id = ?1 AND deleted_at_ms IS NULL",
            [game_id],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(0);
    };
    let mut policy = global_policy(conn)?;
    if let Some(n) = keep_last.and_then(|n| u32::try_from(n).ok()).filter(|n| *n >= 1) {
        policy.keep_last = n;
    }
    let versions = {
        let mut statement = conn.prepare_cached(
            "SELECT id, seq, created_at_ms, pinned, reason, conflict_with, device_id FROM snapshots \
             WHERE game_id = ?1 AND deleted_at_ms IS NULL",
        )?;
        statement
            .query_map([game_id], |row| {
                let reason: String = row.get(4)?;
                Ok(Version {
                    id: row.get(0)?,
                    seq: u64::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
                    created_at_ms: row.get(2)?,
                    pinned: row.get(3)?,
                    conflict: reason == "conflict",
                    conflict_with: row.get(5)?,
                    pre_restore: reason == "pre_restore",
                    device_id: row.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let doomed = victims(&versions, head.as_deref(), needs_review, policy, now);
    let created: HashMap<&str, i64> = versions.iter().map(|v| (v.id.as_str(), v.created_at_ms)).collect();
    let mut trashed = 0;
    for id in &doomed {
        if trash_recent && created.get(id.as_str()).is_some_and(|at| now.0 - at < DAY_MS) {
            conn.execute(
                "UPDATE snapshots SET deleted_at_ms = ?1 WHERE id = ?2",
                params![now.0, id],
            )?;
            trashed += 1;
        } else {
            conn.execute("DELETE FROM snapshots WHERE id = ?1", [id])?;
        }
    }
    if !doomed.is_empty() {
        tracing::info!(
            "rétention : {} version(s) écartée(s) dont {trashed} à la corbeille (jeu n° {game_id})",
            doomed.len()
        );
    }
    Ok(doomed.len())
}

pub fn apply_all(conn: &mut Connection, now: UnixMillis) -> rusqlite::Result<usize> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let games: Vec<i64> = {
        let mut statement = tx.prepare("SELECT id FROM games WHERE deleted_at_ms IS NULL")?;
        statement
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    let mut deleted = 0;
    for id in games {
        deleted += apply(&tx, id, now)?;
    }
    tx.commit()?;
    Ok(deleted)
}

pub fn set_game_keep_last(conn: &Connection, game_id: i64, keep_last: u32) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE games SET keep_last = ?1, updated_at_ms = ?2 WHERE id = ?3",
        params![keep_last, UnixMillis::now().0, game_id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 3_600_000;
    /// Lundi 1er décembre 2025, midi UTC.
    const NOW: i64 = 1_764_590_400_000;

    fn v(seq: u64, created_at_ms: i64) -> Version {
        Version {
            id: format!("v{seq}"),
            seq,
            created_at_ms,
            pinned: false,
            conflict: false,
            conflict_with: None,
            pre_restore: false,
            device_id: "pc".into(),
        }
    }

    fn policy(keep_last: u32, keep_daily: u32, keep_weekly: u32) -> Policy {
        Policy {
            keep_last,
            keep_daily,
            keep_weekly,
        }
    }

    fn kept(versions: &[Version], head: Option<&str>, review: bool, policy: Policy) -> Vec<u64> {
        let doomed = victims(versions, head, review, policy, UnixMillis(NOW));
        let mut kept: Vec<u64> = versions
            .iter()
            .filter(|v| !doomed.contains(&v.id))
            .map(|v| v.seq)
            .collect();
        kept.sort_unstable();
        kept
    }

    #[test]
    fn calendar() {
        assert_eq!(week_of(-3), 0, "lundi 29 décembre 1969");
        assert_eq!(week_of(3), 0, "dimanche 4 janvier 1970");
        assert_eq!(week_of(4), 1, "lundi 5 janvier 1970");
        let today = NOW / DAY_MS;
        assert_eq!(week_of(today), week_of(today + 6), "NOW est un lundi");
        assert_ne!(week_of(today), week_of(today - 1));
    }

    #[test]
    fn table_of_cases() {
        let hourly_today: Vec<Version> = (1..=10).map(|s| v(s, NOW - (10 - s as i64) * HOUR / 2)).collect();
        let one_per_day: Vec<Version> = (1..=30).map(|s| v(s, NOW - (30 - s as i64) * 24 * HOUR)).collect();
        type Case<'a> = (&'a str, Vec<Version>, Option<&'a str>, bool, Policy, Vec<u64>);
        let cases: Vec<Case> = vec![
            (
                "rien à faire",
                vec![v(1, NOW)],
                Some("v1"),
                false,
                policy(1, 0, 0),
                vec![1],
            ),
            (
                "N dernières seulement",
                hourly_today.clone(),
                Some("v10"),
                false,
                policy(3, 0, 0),
                vec![8, 9, 10],
            ),
            (
                "la plus récente du jour en plus",
                hourly_today.clone(),
                Some("v10"),
                false,
                policy(2, 7, 0),
                vec![9, 10],
            ),
            (
                "1 par jour sur 7 jours",
                one_per_day.clone(),
                Some("v30"),
                false,
                policy(1, 7, 0),
                vec![24, 25, 26, 27, 28, 29, 30],
            ),
            (
                "1 par semaine sur 3 semaines (lundi = début de semaine)",
                one_per_day.clone(),
                Some("v30"),
                false,
                policy(1, 0, 3),
                vec![22, 29, 30],
            ),
            (
                "paliers cumulés",
                one_per_day.clone(),
                Some("v30"),
                false,
                policy(2, 2, 5),
                vec![8, 15, 22, 29, 30],
            ),
            (
                "la version actuelle n'est jamais supprimée",
                one_per_day.clone(),
                Some("v3"),
                false,
                policy(1, 0, 0),
                vec![3, 30],
            ),
            (
                "horloge reculée : date future comptée pour aujourd'hui",
                vec![v(1, NOW - 2 * HOUR), v(2, NOW + 72 * HOUR), v(3, NOW - HOUR), v(4, NOW)],
                Some("v1"),
                false,
                policy(1, 1, 0),
                vec![1, 4],
            ),
        ];
        for (name, versions, head, review, policy, expected) in cases {
            assert_eq!(kept(&versions, head, review, policy), expected, "{name}");
        }
    }

    #[test]
    fn pinned_and_conflicts() {
        let mut versions: Vec<Version> = (1..=6).map(|s| v(s, NOW - (60 - s as i64) * 24 * HOUR)).collect();
        versions[1].pinned = true;
        versions[3].conflict = true;
        versions[3].conflict_with = Some("v3".into());
        let none = policy(1, 0, 0);
        assert_eq!(kept(&versions, Some("v6"), true, none), vec![2, 3, 4, 6]);
        assert_eq!(
            kept(&versions, Some("v6"), false, none),
            vec![2, 6],
            "« À vérifier » levé : conflits ordinaires"
        );
    }

    #[test]
    fn set_aside_files_outlive_the_ordinary_policy_for_a_year() {
        let day = 24 * HOUR;
        let set_aside_at = NOW - 40 * day;
        let mut versions = vec![v(1, set_aside_at - HOUR), v(2, set_aside_at), v(3, set_aside_at + HOUR)];
        versions[1].pre_restore = true;
        versions.extend((4..=30).map(|s| v(s, set_aside_at + (s as i64 - 3) * day)));
        for policy in [Policy::default(), policy(1, 0, 0)] {
            let kept = kept(&versions, Some("v30"), false, policy);
            assert!(kept.contains(&2), "mise de côté perdue avec {policy:?}");
            assert!(!kept.contains(&1) && !kept.contains(&3), "{policy:?}");
        }

        let at = |age_days: i64| {
            let mut versions = versions.clone();
            versions[1].created_at_ms = NOW - age_days * day;
            kept(&versions, Some("v30"), false, policy(1, 0, 0)).contains(&2)
        };
        assert!(at(PRE_RESTORE_KEEP_DAYS - 1));
        assert!(
            !at(PRE_RESTORE_KEEP_DAYS),
            "au-delà d'un an, la règle ordinaire reprend"
        );
        assert!(at(-3), "date future : gardée");
    }

    #[test]
    fn only_the_latest_set_asides_of_each_device_get_the_year() {
        let day = 24 * HOUR;
        let mut versions: Vec<Version> = (1..=16).map(|s| v(s, NOW - (40 - s as i64) * day)).collect();
        for version in &mut versions[..14] {
            version.pre_restore = true;
            version.device_id = "deck".into();
        }
        versions[0].device_id = "pc".into();
        assert_eq!(
            kept(&versions, Some("v16"), false, policy(1, 0, 0)),
            vec![1, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 16],
            "10 par appareil, les plus récentes ; le PC garde la sienne"
        );
    }

    #[test]
    fn a_flood_of_versions_spares_the_previous_days() {
        let mut versions: Vec<Version> = (1..=14)
            .map(|s| v(s, NOW - (14 - s as i64) * 24 * HOUR - HOUR))
            .collect();
        versions.extend((15..=500).map(|s| v(s, NOW - 30 * 60_000 + s as i64)));
        let kept = kept(&versions, Some("v500"), false, Policy::default());
        for seq in 8..=13 {
            assert!(kept.contains(&seq), "jour précédent n° {seq} perdu");
        }
        assert!(kept.contains(&6), "semaine d'avant perdue");
        assert!(
            !kept.contains(&14),
            "la rafale écarte les versions du jour même (elles passent par la corbeille)"
        );
        assert_eq!(kept.iter().filter(|s| **s > 14).count(), 20);
    }
}
