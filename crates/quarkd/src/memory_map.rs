//! Where each memory stands on the map of a Project's memory (the app's
//! Atlas): memories of one topic together, topics that say similar things
//! near each other, and within a topic likewise.
//!
//! It is a picture, not a measure: the two directions in which the memories
//! differ most ([`spread`]) place them, then they are moved apart until none
//! covers another. The same memories always give the same map.

use std::collections::{BTreeMap, HashMap};

use quark_systems::{MemoryMap, MemoryPoint, MemoryTopicPlace};
use quark_worker::search::terms;

use crate::store::BookEntry;

/// Length of the vector a memory's words make when it has no embedding.
const WORD_DIMS: usize = 256;
/// Rounds of finding a direction, and of moving things apart.
const ROUNDS: usize = 60;
/// Room between two topics, in the width of a memory.
const GAP: f64 = 2.0;

type At = (f64, f64);

/// Places `entries`, the Project's memories in force.
pub fn place(entries: &[BookEntry]) -> MemoryMap {
    let vectors = vectors(entries);
    let mut topics: BTreeMap<Option<&str>, Vec<usize>> = BTreeMap::new();
    for (i, e) in entries.iter().enumerate() {
        topics.entry(e.topic.as_deref()).or_default().push(i);
    }
    let means: Vec<Vec<f64>> = topics.values().map(|m| mean(&vectors, m)).collect();
    // A disc of n memories one apart is about sqrt(n) wide.
    let radii: Vec<f64> = topics.values().map(|m| (m.len() as f64).sqrt()).collect();
    let far = radii.iter().sum::<f64>();
    let mut centers: Vec<At> = spread(&means)
        .into_iter()
        .map(|(x, y)| (x * far, y * far))
        .collect();
    apart(&mut centers, |a, b| radii[a] + radii[b] + GAP);

    let mut at = vec![(0.0, 0.0); entries.len()];
    for ((members, center), radius) in topics.values().zip(&centers).zip(&radii) {
        let own: Vec<Vec<f64>> = members.iter().map(|&i| vectors[i].clone()).collect();
        for (&i, (x, y)) in members.iter().zip(disc(&spread(&own))) {
            at[i] = (center.0 + x * radius, center.1 + y * radius);
        }
    }
    // Topics are discs of their own by now; what is left is a few close pairs.
    apart(&mut at, |_, _| 1.0);

    let fit = fitting(&at);
    MemoryMap {
        points: entries
            .iter()
            .zip(&at)
            .map(|(e, p)| {
                let (x, y) = fit(*p);
                MemoryPoint {
                    key: e.key.clone(),
                    x,
                    y,
                }
            })
            .collect(),
        topics: topics
            .iter()
            .zip(&centers)
            .filter_map(|((topic, members), c)| {
                let (x, y) = fit(*c);
                Some(MemoryTopicPlace {
                    topic: (*topic)?.to_string(),
                    memories: members.len() as u32,
                    x,
                    y,
                })
            })
            .collect(),
    }
}

/// Each memory as a vector: its embedding when one model made them all,
/// otherwise its words, the rarer the heavier.
fn vectors(entries: &[BookEntry]) -> Vec<Vec<f64>> {
    let one_model = entries.windows(2).all(|w| {
        w[0].embedding_model == w[1].embedding_model
            && w[0].embedding.as_ref().map(Vec::len) == w[1].embedding.as_ref().map(Vec::len)
    });
    if one_model && entries.iter().all(|e| e.embedding.is_some()) {
        return entries
            .iter()
            .filter_map(|e| e.embedding.as_ref())
            .map(|v| v.iter().map(|x| f64::from(*x)).collect())
            .collect();
    }
    let words: Vec<Vec<String>> = entries.iter().map(|e| terms(&e.text)).collect();
    let mut holders: HashMap<&str, usize> = HashMap::new();
    for ws in &words {
        let unique: std::collections::HashSet<&str> = ws.iter().map(String::as_str).collect();
        for w in unique {
            *holders.entry(w).or_default() += 1;
        }
    }
    words
        .iter()
        .map(|ws| {
            let mut v = vec![0.0; WORD_DIMS];
            for w in ws {
                let h = fnv(w);
                let sign = if h & (1 << 40) == 0 { 1.0 } else { -1.0 };
                let weight = (entries.len() as f64 / holders[w.as_str()] as f64).ln();
                v[(h % WORD_DIMS as u64) as usize] += sign * weight;
            }
            let norm = v.iter().map(|x| x * x).sum::<f64>().sqrt();
            if norm > 0.0 {
                v.iter_mut().for_each(|x| *x /= norm);
            }
            v
        })
        .collect()
}

/// FNV-1a: the same in every run, unlike the standard hasher.
fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn mean(vectors: &[Vec<f64>], of: &[usize]) -> Vec<f64> {
    let mut out = vec![0.0; of.first().map_or(0, |&i| vectors[i].len())];
    for &i in of {
        for (o, x) in out.iter_mut().zip(&vectors[i]) {
            *o += x / of.len() as f64;
        }
    }
    out
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// The vectors along the two directions they differ most in (their
/// principal components), each scaled to -1..1.
fn spread(vectors: &[Vec<f64>]) -> Vec<At> {
    let all: Vec<usize> = (0..vectors.len()).collect();
    let middle = mean(vectors, &all);
    let mut rows: Vec<Vec<f64>> = vectors
        .iter()
        .map(|v| v.iter().zip(&middle).map(|(x, m)| x - m).collect())
        .collect();
    let (x, y) = (direction(&mut rows), direction(&mut rows));
    x.into_iter().zip(y).collect()
}

/// How far each row lies along the direction the rows differ most in, which
/// is then taken out of them.
fn direction(rows: &mut [Vec<f64>]) -> Vec<f64> {
    // The longest row is a start that is never at right angles to it all.
    let mut d = rows
        .iter()
        .max_by(|a, b| dot(a, a).total_cmp(&dot(b, b)))
        .cloned()
        .unwrap_or_default();
    for _ in 0..ROUNDS {
        let mut next = vec![0.0; d.len()];
        for r in rows.iter() {
            let along = dot(r, &d);
            for (n, x) in next.iter_mut().zip(r) {
                *n += along * x;
            }
        }
        let norm = dot(&next, &next).sqrt();
        if norm < 1e-12 {
            return vec![0.0; rows.len()];
        }
        next.iter_mut().for_each(|x| *x /= norm);
        d = next;
    }
    let along: Vec<f64> = rows.iter().map(|r| dot(r, &d)).collect();
    for (r, a) in rows.iter_mut().zip(&along) {
        for (x, y) in r.iter_mut().zip(&d) {
            *x -= a * y;
        }
    }
    let most = along.iter().fold(0.0f64, |m, a| m.max(a.abs()));
    along
        .into_iter()
        .map(|a| if most > 0.0 { a / most } else { 0.0 })
        .collect()
}

/// The points spread evenly over a disc of radius 1, each in its own
/// direction from the middle, so one far from the rest leaves no hole.
fn disc(points: &[At]) -> Vec<At> {
    let mut order: Vec<usize> = (0..points.len()).collect();
    let r2 = |i: usize| points[i].0.powi(2) + points[i].1.powi(2);
    order.sort_by(|&a, &b| r2(a).total_cmp(&r2(b)));
    let mut out = vec![(0.0, 0.0); points.len()];
    for (rank, &i) in order.iter().enumerate() {
        let r = (rank as f64 / points.len() as f64).sqrt();
        let angle = points[i].1.atan2(points[i].0);
        out[i] = (r * angle.cos(), r * angle.sin());
    }
    out
}

/// Moves points that are closer than `least` away from each other.
fn apart(at: &mut [At], least: impl Fn(usize, usize) -> f64) {
    for _ in 0..ROUNDS {
        let mut moved = false;
        for a in 0..at.len() {
            for b in a + 1..at.len() {
                let (mut dx, mut dy) = (at[b].0 - at[a].0, at[b].1 - at[a].1);
                let mut d = dx.hypot(dy);
                let need = least(a, b);
                if d >= need - 1e-6 {
                    continue;
                }
                if d < 1e-9 {
                    // One spot: part them in a direction of their own.
                    let angle = (a * 31 + b) as f64;
                    (dx, dy, d) = (angle.cos(), angle.sin(), 1.0);
                    let by = need / 2.0;
                    at[a] = (at[a].0 - dx * by, at[a].1 - dy * by);
                    at[b] = (at[b].0 + dx * by, at[b].1 + dy * by);
                } else {
                    let by = (need - d) / 2.0 / d;
                    at[a] = (at[a].0 - dx * by, at[a].1 - dy * by);
                    at[b] = (at[b].0 + dx * by, at[b].1 + dy * by);
                }
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
}

/// Scales the points' box to 0..1 each way; one point stands in the middle.
fn fitting(at: &[At]) -> impl Fn(At) -> At {
    let edge = |of: fn(&At) -> f64| {
        at.iter()
            .map(of)
            .fold((f64::MAX, f64::MIN), |(l, h), v| (l.min(v), h.max(v)))
    };
    let ((x0, x1), (y0, y1)) = (edge(|p| p.0), edge(|p| p.1));
    let part = |v: f64, lo: f64, hi: f64| {
        if hi - lo < 1e-9 {
            0.5
        } else {
            ((v - lo) / (hi - lo)).clamp(0.0, 1.0)
        }
    };
    move |(x, y)| (part(x, x0, x1), part(y, y0, y1))
}

#[cfg(test)]
mod tests {
    use quark_systems::MemoryKind;

    use super::*;

    fn entry(key: &str, text: &str, topic: Option<&str>) -> BookEntry {
        BookEntry {
            key: key.into(),
            text: text.into(),
            kind: MemoryKind::Fact,
            kind_set: false,
            topic: topic.map(str::to_string),
            valid_from: "2026-12-01T00:00:00Z".into(),
            valid_to: None,
            archived: None,
            superseded_by: None,
            verified_at: None,
            reads: 0,
            last_read: None,
            used_in: vec![],
            embedding: None,
            embedding_model: None,
        }
    }

    #[test]
    fn a_topic_stands_together_and_no_memory_covers_another() {
        let mut entries = Vec::new();
        for i in 0..30 {
            let (topic, words) = match i % 3 {
                0 => (Some("deploys"), "the deploy stack rolls back"),
                1 => (Some("builds"), "cargo vendors the crate for the build"),
                _ => (None, "a thought about the gateway"),
            };
            entries.push(entry(&format!("m{i}"), &format!("{words} {i}"), topic));
        }
        let map = place(&entries);
        assert_eq!(map, place(&entries), "the same map every time");
        assert_eq!(map.points.len(), 30);
        for p in &map.points {
            assert!((0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y));
        }
        for (i, a) in map.points.iter().enumerate() {
            for b in &map.points[i + 1..] {
                assert!((a.x - b.x).hypot(a.y - b.y) > 0.01, "{} {}", a.key, b.key);
            }
        }
        let names: Vec<_> = map.topics.iter().map(|t| t.topic.as_str()).collect();
        assert_eq!(names, ["builds", "deploys"]);
        // Each is nearer its own topic's middle than the other's.
        for (e, p) in entries.iter().zip(&map.points) {
            let Some(own) = e.topic.as_deref() else {
                continue;
            };
            let d = |t: &MemoryTopicPlace| (t.x - p.x).hypot(t.y - p.y);
            let (mine, other): (Vec<_>, Vec<_>) = map.topics.iter().partition(|t| t.topic == own);
            assert!(d(mine[0]) < d(other[0]), "{}", p.key);
        }
    }

    #[test]
    fn few_and_equal_memories_have_a_place_too() {
        assert!(place(&[]).points.is_empty());
        let one = place(&[entry("a", "x", None)]);
        assert_eq!((one.points[0].x, one.points[0].y), (0.5, 0.5));
        let same = place(&[entry("a", "x y", None), entry("b", "x y", None)]);
        assert_ne!(
            (same.points[0].x, same.points[0].y),
            (same.points[1].x, same.points[1].y)
        );
    }
}
