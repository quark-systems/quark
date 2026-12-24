//! Finding the memories that bear on some words.
//!
//! Words are matched one by one (not as a phrase) and weighed by how rare
//! they are among the Project's memories (BM25), so `s1b dev deployment`
//! finds a memory that has the three words apart. Nothing here reads a
//! model: quarkd adds embeddings on top when the machine has them.

use std::collections::{BTreeMap, HashMap, HashSet};

/// Words that say nothing about what a memory is about.
const STOP: &[&str] = &[
    "a", "about", "after", "all", "also", "an", "and", "any", "are", "as", "at", "be", "been",
    "before", "but", "by", "can", "do", "does", "each", "for", "from", "had", "has", "have", "how",
    "if", "in", "into", "is", "it", "its", "more", "no", "not", "of", "on", "one", "only", "or",
    "other", "our", "own", "same", "so", "than", "that", "the", "their", "them", "then", "there",
    "these", "they", "this", "those", "to", "use", "used", "uses", "was", "we", "were", "what",
    "when", "where", "which", "who", "why", "will", "with", "would", "you", "your",
];

/// A word as it is matched: lower case, without a plural `s`.
fn stem(word: &str) -> String {
    let w = word.to_lowercase();
    let plain = w.is_ascii() && w.len() > 3;
    if plain && w.ends_with("ies") && w.len() > 4 {
        return format!("{}y", &w[..w.len() - 3]);
    }
    if plain && w.ends_with('s') && !w.ends_with("ss") && !w.ends_with("us") && !w.ends_with("is") {
        return w[..w.len() - 1].to_string();
    }
    w
}

/// The words of `text` worth matching, in order, repeats kept.
pub fn terms(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(stem)
        .filter(|w| w.chars().count() > 1 && !STOP.contains(&w.as_str()))
        .collect()
}

/// How one memory answers a query.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Match {
    /// The BM25 score; only its order means anything.
    pub score: f64,
    /// How many different words of the query it has.
    pub words: usize,
    /// How many of those are rare: in at most a tenth of the memories.
    pub rare: usize,
}

struct Doc {
    counts: HashMap<String, f64>,
    len: f64,
    /// The weights of the text's own words, scaled to a length of 1.
    weights: HashMap<String, f64>,
}

/// How telling a word is that `df` of `n` memories have.
fn idf(df: usize, n: usize) -> f64 {
    let (df, n) = (df as f64, n as f64);
    (1.0 + (n - df + 0.5) / (df + 0.5)).ln()
}

/// A Project's memories, ready to be searched and compared.
pub struct Index {
    docs: BTreeMap<String, Doc>,
    /// How many memories have each word.
    df: HashMap<String, usize>,
    mean_len: f64,
}

impl Index {
    /// Indexes `memories` by key and text. A key's words count, as they are
    /// the first words of the text it was made from.
    pub fn new<'a>(memories: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut docs = BTreeMap::new();
        let mut df: HashMap<String, usize> = HashMap::new();
        for (key, text) in memories {
            let mut counts: HashMap<String, f64> = HashMap::new();
            for t in terms(text) {
                *counts.entry(t).or_default() += 1.0;
            }
            let weights = counts.clone();
            for t in terms(key) {
                counts.entry(t).or_insert(1.0);
            }
            for t in counts.keys() {
                *df.entry(t.clone()).or_default() += 1;
            }
            let len = counts.values().sum();
            docs.insert(
                key.to_string(),
                Doc {
                    counts,
                    len,
                    weights,
                },
            );
        }
        let mean_len =
            docs.values().map(|d| d.len).sum::<f64>().max(1.0) / docs.len().max(1) as f64;
        let n = docs.len();
        for d in docs.values_mut() {
            for (t, w) in d.weights.iter_mut() {
                *w = (1.0 + w.ln()) * idf(df[t], n);
            }
            let norm = d.weights.values().map(|w| w * w).sum::<f64>().sqrt();
            if norm > 0.0 {
                d.weights.values_mut().for_each(|w| *w /= norm);
            }
        }
        Self { docs, df, mean_len }
    }

    fn idf(&self, term: &str) -> f64 {
        idf(self.df.get(term).copied().unwrap_or(0), self.docs.len())
    }

    /// Whether at most a tenth of the memories (or two) have `term`.
    fn rare(&self, term: &str) -> bool {
        self.df
            .get(term)
            .is_some_and(|&n| n <= 2.max(self.docs.len() / 10))
    }

    /// The memories with a word of `query`, by key.
    pub fn search(&self, query: &str) -> BTreeMap<String, Match> {
        const K: f64 = 1.2;
        const B: f64 = 0.75;
        let words: HashSet<String> = terms(query).into_iter().collect();
        let mut out = BTreeMap::new();
        for (key, d) in &self.docs {
            let mut m = Match {
                score: 0.0,
                words: 0,
                rare: 0,
            };
            for w in &words {
                let Some(&n) = d.counts.get(w) else { continue };
                m.words += 1;
                m.rare += usize::from(self.rare(w));
                m.score +=
                    self.idf(w) * n * (K + 1.0) / (n + K * (1.0 - B + B * d.len / self.mean_len));
            }
            if m.words > 0 {
                out.insert(key.clone(), m);
            }
        }
        out
    }

    /// How alike two memories are by their words, 0 to 1 (the cosine of
    /// their word weights). 0 when either is not here.
    pub fn alike(&self, a: &str, b: &str) -> f64 {
        let (Some(a), Some(b)) = (self.docs.get(a), self.docs.get(b)) else {
            return 0.0;
        };
        let (few, many) = if a.weights.len() <= b.weights.len() {
            (a, b)
        } else {
            (b, a)
        };
        few.weights
            .iter()
            .filter_map(|(t, w)| Some(w * many.weights.get(t)?))
            .sum()
    }
}

/// `memories` that answer `query`, best first: every one with a word of it,
/// those with more of its words ahead when they score alike.
pub fn ranked(memories: &BTreeMap<String, String>, query: &str) -> Vec<String> {
    let index = Index::new(memories.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let mut found: Vec<(String, Match)> = index.search(query).into_iter().collect();
    found.sort_by(|(ka, a), (kb, b)| b.score.total_cmp(&a.score).then_with(|| ka.cmp(kb)));
    found.into_iter().map(|(k, _)| k).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mems(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn words_match_apart_and_in_any_form() {
        let m = mems(&[
            ("s1b", "A worker runs the dev stack's deployment of S1b."),
            ("rust", "Vendor the crates before building."),
        ]);
        // As one phrase, neither memory says this.
        assert_eq!(ranked(&m, "s1b dev deployment"), ["s1b"]);
        assert_eq!(ranked(&m, "crate policies"), ["rust"]);
        assert!(ranked(&m, "the of and").is_empty());
        assert!(ranked(&m, "kubernetes").is_empty());
    }

    #[test]
    fn rare_words_weigh_more() {
        let mut m: BTreeMap<String, String> = (0..20)
            .map(|i| (format!("k{i:02}"), format!("the gateway stack part {i}")))
            .collect();
        m.insert("moto".into(), "moto stands in for Glue".into());
        let index = Index::new(m.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        let hits = index.search("gateway moto");
        assert_eq!(ranked(&m, "gateway moto")[0], "moto");
        assert_eq!((hits["moto"].words, hits["moto"].rare), (1, 1));
        assert_eq!((hits["k03"].words, hits["k03"].rare), (1, 0));
    }

    #[test]
    fn near_copies_are_alike_and_others_are_not() {
        let m = mems(&[
            (
                "a",
                "Two gateway processes on one stack drop each other's users",
            ),
            (
                "b",
                "Two gateway processes on one stack fight over each other's users",
            ),
            ("c", "The box needs vendored crates copied from the laptop"),
        ]);
        let i = Index::new(m.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        // Three memories make every word rare, so the few that differ weigh
        // more than they would in a real Project.
        assert!(i.alike("a", "b") > 0.4, "{}", i.alike("a", "b"));
        assert!(i.alike("a", "c") < 0.1);
        assert!((i.alike("a", "a") - 1.0).abs() < 1e-9);
        assert_eq!(i.alike("a", "gone"), 0.0);
    }
}
