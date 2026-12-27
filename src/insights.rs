//! Аналитика «Нити»: PageRank по графу ссылок, достоверность, зрелость решений,
//! вопросы без ответа и записи-не-факты.

use crate::error::Result;
use crate::model::{Confidence, Kind, Note, NoteFilter, Scope};
use crate::store::Store;
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};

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
    /// Чистые доказательства: support − contradict.
    pub evidence: f64,
    pub support: f64,
    pub contradict: f64,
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
    pub calibration: Calibration,
}

/// Калибровка уверенности по журналу изменений.
///
/// `moved_to_fact` — сколько заметок, когда-либо бывших гипотезами, сейчас имеют
/// уверенность «факт». Это пользовательская классификация, а не независимая проверка:
/// подтверждение и опровержение считаются отдельно по входящим ссылкам.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Calibration {
    pub current_facts: usize,
    pub current_hypotheses: usize,
    pub current_observations: usize,
    pub hypotheses_total: usize,
    pub moved_to_fact: usize,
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
    let typed_by_note: HashMap<i64, Vec<(i64, Option<String>)>> = notes
        .iter()
        .map(|note| {
            (
                note.id,
                crate::model::extract_typed_links(&note.body)
                    .into_iter()
                    .map(|link| (link.id, link.relation))
                    .collect(),
            )
        })
        .collect();
    let mut support_in: HashMap<i64, f64> = HashMap::new();
    let mut contradict_in: HashMap<i64, f64> = HashMap::new();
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
            // Отношение «опровергает» уменьшает доказательства, «подтверждает» — плюс.
            let relation = typed_by_note
                .get(&from)
                .and_then(|links| links.iter().find(|(id, _)| *id == to))
                .and_then(|(_, rel)| rel.as_deref());
            let negative = match relation {
                Some(rel) => {
                    let lower = rel.to_lowercase();
                    lower.contains("опроверг")
                        || lower.contains("contradict")
                        || lower.contains("не согласен")
                }
                None => false,
            };
            if negative {
                *contradict_in.entry(to).or_insert(0.0) += weight;
            } else {
                *support_in.entry(to).or_insert(0.0) += weight;
            }
        }
    }
    let mut evidence_in: HashMap<i64, f64> = HashMap::new();
    for id in support_in.keys().chain(contradict_in.keys()) {
        let support = support_in.get(id).copied().unwrap_or(0.0);
        let contradict = contradict_in.get(id).copied().unwrap_or(0.0);
        evidence_in.insert(*id, support - contradict);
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
                support: support_in.get(&note.id).copied().unwrap_or(0.0),
                contradict: contradict_in.get(&note.id).copied().unwrap_or(0.0),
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

    let history = store.confidence_history()?;
    let mut ever_hypothesis: HashSet<i64> = notes
        .iter()
        .filter(|note| note.confidence == Confidence::Hypothesis)
        .map(|note| note.id)
        .collect();
    for change in &history {
        if change.old.as_deref() == Some("hypothesis") || change.new == "hypothesis" {
            ever_hypothesis.insert(change.note_id);
        }
    }
    let current_fact_ids: HashSet<i64> = notes
        .iter()
        .filter(|note| note.confidence == Confidence::Fact)
        .map(|note| note.id)
        .collect();
    let calibration = Calibration {
        current_facts: notes
            .iter()
            .filter(|n| n.confidence == Confidence::Fact)
            .count(),
        current_hypotheses: notes
            .iter()
            .filter(|n| n.confidence == Confidence::Hypothesis)
            .count(),
        current_observations: notes
            .iter()
            .filter(|n| n.confidence == Confidence::Observation)
            .count(),
        hypotheses_total: ever_hypothesis.len(),
        moved_to_fact: ever_hypothesis
            .iter()
            .filter(|id| current_fact_ids.contains(id))
            .count(),
    };

    Ok(Insights {
        notes_total: all_notes.len(),
        active: notes.len(),
        edges: edges.len(),
        top,
        unanswered_questions,
        non_facts,
        mature_decisions,
        calibration,
    })
}

/// Оценки одной заметки для экспорта в Obsidian: (достоверность, support, contradict, maturity).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoteScores {
    pub reliability: f64,
    pub support: f64,
    pub contradict: f64,
    pub maturity: Option<f64>,
}

/// Посчитать оценки достоверности/доказательств/зрелости по всем активным заметкам.
pub fn scores(store: &Store, now: DateTime<Utc>) -> Result<HashMap<i64, NoteScores>> {
    let all_notes = store.list_notes(&NoteFilter {
        scope: Scope::All,
        ..Default::default()
    })?;
    let notes: Vec<Note> = all_notes.into_iter().filter(|n| !n.archived).collect();
    let active_ids: std::collections::HashSet<i64> = notes.iter().map(|n| n.id).collect();
    let edges: Vec<(i64, i64)> = store
        .all_links()?
        .into_iter()
        .filter(|(from, to)| active_ids.contains(from) && active_ids.contains(to))
        .collect();
    let kind_by_id: HashMap<i64, Kind> = notes.iter().map(|n| (n.id, n.kind)).collect();
    let conf_by_id: HashMap<i64, Confidence> = notes.iter().map(|n| (n.id, n.confidence)).collect();
    let typed_by_note: HashMap<i64, Vec<(i64, Option<String>)>> = notes
        .iter()
        .map(|note| {
            (
                note.id,
                crate::model::extract_typed_links(&note.body)
                    .into_iter()
                    .map(|link| (link.id, link.relation))
                    .collect(),
            )
        })
        .collect();
    let mut support_in: HashMap<i64, f64> = HashMap::new();
    let mut contradict_in: HashMap<i64, f64> = HashMap::new();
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
            let relation = typed_by_note
                .get(&from)
                .and_then(|links| links.iter().find(|(id, _)| *id == to))
                .and_then(|(_, rel)| rel.as_deref());
            let negative = relation.is_some_and(|rel| {
                let lower = rel.to_lowercase();
                lower.contains("опроверг")
                    || lower.contains("contradict")
                    || lower.contains("не согласен")
            });
            if negative {
                *contradict_in.entry(to).or_insert(0.0) += weight;
            } else {
                *support_in.entry(to).or_insert(0.0) += weight;
            }
        }
    }
    let mut out = HashMap::new();
    for note in &notes {
        let support = support_in.get(&note.id).copied().unwrap_or(0.0);
        let contradict = contradict_in.get(&note.id).copied().unwrap_or(0.0);
        let evidence = support - contradict;
        let outgoing = outgoing_count.get(&note.id).copied().unwrap_or(0.0);
        let visits = note.visits.max(0) as f64;
        let base = confidence_prior(note.confidence);
        let reliability =
            1.0 - (1.0 - base) * (-(0.6 * evidence + 0.2 * outgoing + 0.1 * visits)).exp();
        let maturity = if note.kind == Kind::Decision {
            let age_days = (now - note.created_at).num_days().max(0) as f64;
            let age_factor = 1.0 - (-age_days / 14.0).exp();
            Some(
                (0.45 * confidence_weight(note.confidence)
                    + 0.30 * (1.0 - (-evidence / 2.0).exp())
                    + 0.15 * (visits / 5.0).min(1.0)
                    + 0.10 * age_factor)
                    .clamp(0.0, 1.0),
            )
        } else {
            None
        };
        out.insert(
            note.id,
            NoteScores {
                reliability: reliability.clamp(0.0, 1.0),
                support,
                contradict,
                maturity,
            },
        );
    }
    Ok(out)
}

/// Кандидат для умного `revisit --smart`.
#[derive(Debug, Clone, PartialEq)]
pub struct SmartRevisit {
    pub note: Note,
    pub score: f64,
    pub stale_days: f64,
    pub centrality: f64,
    pub unfinished: bool,
}

/// Умный порядок «Перечитать»:
/// `score = stale_days · (1 + 0.5·centrality_norm) · (1 + 0.5·unfinished)`.
pub fn smart_revisit(store: &Store, now: DateTime<Utc>) -> Result<Vec<SmartRevisit>> {
    let all_notes = store.list_notes(&NoteFilter {
        scope: Scope::All,
        ..Default::default()
    })?;
    let notes: Vec<Note> = all_notes.into_iter().filter(|n| !n.archived).collect();
    let active_ids: std::collections::HashSet<i64> = notes.iter().map(|n| n.id).collect();
    let edges: Vec<(i64, i64)> = store
        .all_links()?
        .into_iter()
        .filter(|(from, to)| active_ids.contains(from) && active_ids.contains(to))
        .collect();
    let ranks = pagerank(&notes, &edges);
    let max_rank = ranks.values().copied().fold(0.0_f64, f64::max);
    let kind_by_id: HashMap<i64, Kind> = notes.iter().map(|n| (n.id, n.kind)).collect();
    let mut evidence_in: HashMap<i64, f64> = HashMap::new();
    for &(from, to) in &edges {
        if let Some(kind) = kind_by_id.get(&from)
            && matches!(kind, Kind::Decision | Kind::Finding)
        {
            *evidence_in.entry(to).or_insert(0.0) += 1.0;
        }
    }
    let mut out: Vec<SmartRevisit> = notes
        .iter()
        .map(|note| {
            let last = note.last_visited_at.unwrap_or(note.created_at);
            let stale_days = ((now - last).num_minutes() as f64 / 1440.0).max(0.0);
            let centrality = ranks.get(&note.id).copied().unwrap_or(0.0);
            let centrality_norm = if max_rank > 0.0 {
                centrality / max_rank
            } else {
                0.0
            };
            let unfinished = note.kind == Kind::Question
                && evidence_in.get(&note.id).copied().unwrap_or(0.0) <= 0.0;
            let score = (stale_days + 0.01)
                * (1.0 + 0.5 * centrality_norm)
                * (1.0 + if unfinished { 0.5 } else { 0.0 });
            SmartRevisit {
                note: note.clone(),
                score,
                stale_days,
                centrality: centrality_norm,
                unfinished,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.note.id.cmp(&b.note.id))
    });
    Ok(out)
}

/// Похожая заметка с разбивкой оценки.
#[derive(Debug, Clone, PartialEq)]
pub struct RelatedNote {
    pub note: Note,
    pub score: f64,
    pub text_score: f64,
    pub linked: bool,
    pub shared_tags: usize,
    pub same_thread: bool,
}

fn tokenize(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 2)
        .map(|w| w.to_lowercase())
        .collect()
}

fn tfidf_vectors(notes: &[Note]) -> Vec<HashMap<String, f64>> {
    let docs: Vec<Vec<String>> = notes.iter().map(|n| tokenize(&n.body)).collect();
    let n = docs.len() as f64;
    let mut df: HashMap<String, f64> = HashMap::new();
    for doc in &docs {
        let unique: HashSet<&String> = doc.iter().collect();
        for term in unique {
            *df.entry(term.clone()).or_insert(0.0) += 1.0;
        }
    }
    docs.iter()
        .map(|doc| {
            let mut tf: HashMap<String, f64> = HashMap::new();
            for term in doc {
                *tf.entry(term.clone()).or_insert(0.0) += 1.0;
            }
            tf.into_iter()
                .map(|(term, count)| {
                    let idf = (n / df.get(&term).copied().unwrap_or(1.0)).ln() + 1.0;
                    (term, count * idf)
                })
                .collect()
        })
        .collect()
}

fn cosine(a: &HashMap<String, f64>, b: &HashMap<String, f64>) -> f64 {
    let mut dot = 0.0;
    for (term, va) in a {
        if let Some(vb) = b.get(term) {
            dot += va * vb;
        }
    }
    let na = a.values().map(|v| v * v).sum::<f64>().sqrt();
    let nb = b.values().map(|v| v * v).sum::<f64>().sqrt();
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na * nb)
    }
}

/// Найти похожие активные заметки для `id`:
/// `score = 0.65·tfidf_cosine + 0.20·прямая_ссылка + 0.10·общие_теги + 0.05·та_же_нить`.
pub fn related(store: &Store, id: i64, limit: usize) -> Result<Vec<RelatedNote>> {
    let target = store.get_note(id)?;
    let mut pool = store.list_notes(&NoteFilter {
        scope: Scope::Active,
        ..Default::default()
    })?;
    if !pool.iter().any(|n| n.id == id) {
        pool.push(target.clone());
    }
    let vectors = tfidf_vectors(&pool);
    let target_idx = pool.iter().position(|n| n.id == id).unwrap();
    let edges = store.all_links()?;
    let target_tags: HashSet<String> = target.tags.iter().map(|t| t.to_lowercase()).collect();

    let mut out: Vec<RelatedNote> = Vec::new();
    for (idx, note) in pool.iter().enumerate() {
        if note.id == id {
            continue;
        }
        let text_score = cosine(&vectors[target_idx], &vectors[idx]);
        let linked = edges
            .iter()
            .any(|(a, b)| (*a == id && *b == note.id) || (*a == note.id && *b == id));
        let shared_tags = note
            .tags
            .iter()
            .filter(|t| target_tags.contains(&t.to_lowercase()))
            .count();
        let same_thread = target.thread_id.is_some() && target.thread_id == note.thread_id;
        let score = 0.65 * text_score
            + if linked { 0.20 } else { 0.0 }
            + 0.10 * (shared_tags as f64 / 2.0).min(1.0)
            + if same_thread { 0.05 } else { 0.0 };
        if score < 0.01 {
            continue;
        }
        out.push(RelatedNote {
            note: note.clone(),
            score,
            text_score,
            linked,
            shared_tags,
            same_thread,
        });
    }
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.note.id.cmp(&a.note.id))
    });
    out.truncate(limit);
    Ok(out)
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

    #[test]
    fn contradiction_lowers_reliability() {
        let make_store = |body: &str| {
            let mut store = Store::open_in_memory().unwrap();
            store
                .add_note(
                    &NewNote::new("Целевая гипотеза").confidence(Confidence::Hypothesis),
                    at(20, 10),
                )
                .unwrap();
            store
                .add_note(&NewNote::new(body).kind(Kind::Decision), at(21, 10))
                .unwrap();
            store
        };
        let support = make_store("Подтверждает [[#1|подтверждает]]");
        let contradict = make_store("Опровергает [[#1|опровергает]]");
        let s1 = compute(&support, at(27, 10), 10).unwrap();
        let s2 = compute(&contradict, at(27, 10), 10).unwrap();
        let reliability = |ins: &Insights| {
            ins.non_facts
                .iter()
                .find(|item| item.note.id == 1)
                .unwrap()
                .reliability
        };
        assert!(reliability(&s1) > 0.35);
        assert!(reliability(&s2) < reliability(&s1));
        assert!(reliability(&s2) >= 0.0);
        let c1 = s1.non_facts.iter().find(|i| i.note.id == 1).unwrap();
        let c2 = s2.non_facts.iter().find(|i| i.note.id == 1).unwrap();
        assert!(c1.support > 0.0 && c1.contradict == 0.0);
        assert!(c2.support == 0.0 && c2.contradict > 0.0);
    }

    #[test]
    fn smart_revisit_boosts_unanswered_questions() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .add_note(
                &NewNote::new("Открытый вопрос?").kind(Kind::Question),
                at(20, 10),
            )
            .unwrap();
        store
            .add_note(&NewNote::new("Обычная мысль"), at(20, 10))
            .unwrap();
        let order = smart_revisit(&store, at(27, 10)).unwrap();
        assert_eq!(order.len(), 2);
        assert_eq!(order[0].note.id, 1);
        assert!(order[0].unfinished);
        assert!(order[0].score > order[1].score);
        assert!(!order[1].unfinished);
    }

    #[test]
    fn related_finds_text_neighbours_and_boosts_links() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .add_note(
                &NewNote::new("SQLite FTS5 триграммы и поиск по памяти")
                    .thread("Память")
                    .tags(["поиск", "sqlite"]),
                at(20, 10),
            )
            .unwrap();
        store
            .add_note(
                &NewNote::new("SQLite FTS5 поиск по русским подстрокам")
                    .thread("Память")
                    .tags(["поиск"]),
                at(21, 10),
            )
            .unwrap();
        store
            .add_note(&NewNote::new("Рецепт борща со сметаной"), at(22, 10))
            .unwrap();
        store
            .add_note(
                &NewNote::new("Ссылка на [[#3]] без общих слов").thread("Другое"),
                at(23, 10),
            )
            .unwrap();

        let items = related(&store, 1, 5).unwrap();
        assert_eq!(items[0].note.id, 2, "{items:?}");
        assert!(items[0].text_score > 0.2);
        assert!(!items[0].linked);
        assert!(items[0].shared_tags >= 1);
        assert!(!items.iter().any(|item| item.note.id == 3));
        let linked = related(&store, 3, 5).unwrap();
        assert!(linked.iter().any(|item| item.note.id == 4 && item.linked));
        assert_eq!(
            related(&store, 999, 5).unwrap_err().to_string(),
            "заметка #999 не найдена"
        );
    }
}
