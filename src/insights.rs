//! Аналитика «Нити»: PageRank по графу ссылок, достоверность, зрелость решений,
//! вопросы без ответа и записи-не-факты.

use crate::error::Result;
use crate::model::{Confidence, Kind, Note, NoteFilter, Scope};
use crate::store::Store;
use chrono::{DateTime, Utc};
use std::collections::HashMap;

/// Заметка с оценкой центральности (PageRank).
#[derive(Debug, Clone, PartialEq)]
pub struct RankedNote {
    pub note: Note,
    pub score: f64,
}

/// Заметка с оценками достоверности и (для решений) зрелости.
#[derive(Debug, Clone, PartialEq)]
pub struct ScoredNote {
    pub note: Note,
    pub reliability: f64,
    pub evidence: f64,
    pub maturity: Option<f64>,
}

/// Сводный отчёт `nit insights`.
#[derive(Debug, Clone)]
pub struct Insights {
    pub notes_total: usize,
    pub active: usize,
    pub edges: usize,
    pub top: Vec<RankedNote>,
    pub unanswered_questions: Vec<Note>,
    pub non_facts: Vec<ScoredNote>,
    pub mature_decisions: Vec<ScoredNote>,
}

fn confidence_prior(confidence: Confidence) -> f64 {
    match confidence {
        Confidence::Fact => 0.60,
        Confidence::Observation => 0.50,
        Confidence::Hypothesis => 0.35,
    }
}

fn confidence_weight(confidence: Confidence) -> f64 {
    match confidence {
        Confidence::Fact => 1.0,
        Confidence::Observation => 0.75,
        Confidence::Hypothesis => 0.50,
    }
}

/// PageRank по направленному графу ссылок (d = 0.85, 30 итераций).
fn pagerank(notes: &[Note], edges: &[(i64, i64)]) -> HashMap<i64, f64> {
    let n = notes.len();
    let mut out: HashMap<i64, f64> = HashMap::new();
    if n == 0 {
        return out;
    }
    let index: HashMap<i64, usize> = notes
        .iter()
        .enumerate()
        .map(|(i, note)| (note.id, i))
        .collect();
    let mut adjacency: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(from, to) in edges {
        if let (Some(&i), Some(&j)) = (index.get(&from), index.get(&to)) {
            adjacency[i].push(j);
        }
    }
    let d = 0.85;
    let mut rank = vec![1.0 / n as f64; n];
    for _ in 0..30 {
        let mut next = vec![(1.0 - d) / n as f64; n];
        let mut dangling = 0.0;
        for (i, node_rank) in rank.iter().enumerate() {
            if adjacency[i].is_empty() {
                dangling += *node_rank;
            } else {
                let share = d * *node_rank / adjacency[i].len() as f64;
                for &j in &adjacency[i] {
                    next[j] += share;
                }
            }
        }
        let extra = d * dangling / n as f64;
        for value in &mut next {
            *value += extra;
        }
        rank = next;
    }
    for (i, note) in notes.iter().enumerate() {
        out.insert(note.id, rank[i]);
    }
    out
}

/// Посчитать инсайты по активным заметкам.
pub fn compute(store: &Store, now: DateTime<Utc>, limit: usize) -> Result<Insights> {
    let all_notes = store.list_notes(&NoteFilter {
        scope: Scope::All,
        ..Default::default()
    })?;
    let notes: Vec<Note> = all_notes
        .iter()
        .filter(|note| !note.archived)
        .cloned()
        .collect();
    let active_ids: std::collections::HashSet<i64> = notes.iter().map(|n| n.id).collect();
    let edges: Vec<(i64, i64)> = store
        .all_links()?
        .into_iter()
        .filter(|(from, to)| active_ids.contains(from) && active_ids.contains(to))
        .collect();

    let kind_by_id: HashMap<i64, Kind> = notes.iter().map(|n| (n.id, n.kind)).collect();
    let conf_by_id: HashMap<i64, Confidence> = notes.iter().map(|n| (n.id, n.confidence)).collect();
    let mut evidence_in: HashMap<i64, f64> = HashMap::new();
    let mut outgoing_count: HashMap<i64, f64> = HashMap::new();
    for &(from, to) in &edges {
        *outgoing_count.entry(from).or_insert(0.0) += 1.0;
        if let Some(kind) = kind_by_id.get(&from)
            && matches!(kind, Kind::Decision | Kind::Finding)
        {
            let weight = conf_by_id
                .get(&from)
                .copied()
                .map(confidence_weight)
                .unwrap_or(1.0);
            *evidence_in.entry(to).or_insert(0.0) += weight;
        }
    }

    let ranks = pagerank(&notes, &edges);
    let mut top: Vec<RankedNote> = notes
        .iter()
        .map(|note| RankedNote {
            note: note.clone(),
            score: ranks.get(&note.id).copied().unwrap_or(0.0),
        })
        .collect();
    top.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.note.id.cmp(&a.note.id))
    });
    top.truncate(limit);

    let scored: Vec<ScoredNote> = notes
        .iter()
        .map(|note| {
            let evidence = evidence_in.get(&note.id).copied().unwrap_or(0.0);
            let outgoing = outgoing_count.get(&note.id).copied().unwrap_or(0.0);
            let visits = note.visits.max(0) as f64;
            let base = confidence_prior(note.confidence);
            let reliability =
                1.0 - (1.0 - base) * (-(0.6 * evidence + 0.2 * outgoing + 0.1 * visits)).exp();
            let maturity = if note.kind == Kind::Decision {
                let age_days = (now - note.created_at).num_days().max(0) as f64;
                let age_factor = 1.0 - (-age_days / 14.0).exp();
                let maturity = 0.45 * confidence_weight(note.confidence)
                    + 0.30 * (1.0 - (-evidence / 2.0).exp())
                    + 0.15 * (visits / 5.0).min(1.0)
                    + 0.10 * age_factor;
                Some(maturity.clamp(0.0, 1.0))
            } else {
                None
            };
            ScoredNote {
                note: note.clone(),
                reliability: reliability.clamp(0.0, 1.0),
                evidence,
                maturity,
            }
        })
        .collect();

    let mut unanswered_questions: Vec<Note> = notes
        .iter()
        .filter(|note| {
            note.kind == Kind::Question && evidence_in.get(&note.id).copied().unwrap_or(0.0) <= 0.0
        })
        .cloned()
        .collect();
    unanswered_questions.sort_by_key(|n| n.created_at);
    unanswered_questions.truncate(limit);

    let mut non_facts: Vec<ScoredNote> = scored
        .iter()
        .filter(|item| item.note.confidence != Confidence::Fact)
        .cloned()
        .collect();
    non_facts.sort_by(|a, b| {
        b.reliability
            .partial_cmp(&a.reliability)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.note.id.cmp(&b.note.id))
    });
    non_facts.truncate(limit);

    let mut mature_decisions: Vec<ScoredNote> = scored
        .iter()
        .filter(|item| item.maturity.is_some())
        .cloned()
        .collect();
    mature_decisions.sort_by(|a, b| {
        b.maturity
            .unwrap_or(0.0)
            .partial_cmp(&a.maturity.unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.note.id.cmp(&b.note.id))
    });
    mature_decisions.truncate(limit);

    Ok(Insights {
        notes_total: all_notes.len(),
        active: notes.len(),
        edges: edges.len(),
        top,
        unanswered_questions,
        non_facts,
        mature_decisions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Kind, NewNote};
    use chrono::TimeZone;

    fn at(day: u32, hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, day, hour, 0, 0).unwrap()
    }

    #[test]
    fn pagerank_prefers_linked_targets() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .add_note(&NewNote::new("Центральная мысль"), at(20, 10))
            .unwrap();
        store
            .add_note(&NewNote::new("Ссылается на [[#1]]"), at(21, 10))
            .unwrap();
        store
            .add_note(&NewNote::new("Ещё одна ссылка на [[#1]]"), at(21, 11))
            .unwrap();
        let ins = compute(&store, at(27, 10), 10).unwrap();
        assert_eq!(ins.edges, 2);
        assert_eq!(ins.top[0].note.id, 1);
        assert!(ins.top[0].score > ins.top[1].score);
    }

    #[test]
    fn reliability_maturity_and_unanswered_questions() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .add_note(
                &NewNote::new("Почему небо синее?").kind(Kind::Question),
                at(20, 10),
            )
            .unwrap();
        store
            .add_note(
                &NewNote::new("Решение: рассеяние [[#1]]")
                    .kind(Kind::Decision)
                    .confidence(Confidence::Fact),
                at(21, 10),
            )
            .unwrap();
        store
            .add_note(
                &NewNote::new("Находка: эксперимент [[#2]]")
                    .kind(Kind::Finding)
                    .confidence(Confidence::Observation),
                at(22, 10),
            )
            .unwrap();
        store
            .add_note(
                &NewNote::new("Гипотеза: рассеяние резонансное [[#2]]")
                    .confidence(Confidence::Hypothesis),
                at(23, 10),
            )
            .unwrap();
        let ins = compute(&store, at(27, 10), 10).unwrap();
        assert!(ins.unanswered_questions.is_empty());
        let decision = ins
            .mature_decisions
            .iter()
            .find(|item| item.note.id == 2)
            .unwrap();
        assert!(decision.evidence > 0.0);
        assert!(decision.maturity.unwrap() > 0.5);
        assert!(decision.reliability > 0.6);
    }
}
