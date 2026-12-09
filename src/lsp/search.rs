//! Rank link suggestions without changing the text that the editor inserts.

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Rank {
    ExactId,
    IdPrefix,
    Title(usize),
    Body(usize),
}

pub(super) struct Query {
    text: String,
    terms: Vec<String>,
}

impl Query {
    pub(super) fn new(text: &str) -> Self {
        let text = text.trim().to_lowercase();
        let terms = text.split_whitespace().map(str::to_owned).collect();
        Self { text, terms }
    }

    pub(super) fn find(&self, id: &str, title: &str, body: &str) -> Option<(Rank, Option<String>)> {
        if id == self.text {
            return Some((Rank::ExactId, None));
        }
        if id.starts_with(&self.text) {
            return Some((Rank::IdPrefix, None));
        }
        if let Some((score, _)) = self.field(title) {
            return Some((Rank::Title(score), None));
        }
        let (score, start) = self.field(body)?;
        Some((Rank::Body(score), Some(excerpt(body, start))))
    }

    // Each query term must match a word in this field. Prefer fewer skipped letters.
    fn field(&self, text: &str) -> Option<(usize, usize)> {
        let mut best = vec![None; self.terms.len()];
        for (index, word) in text.split_whitespace().enumerate() {
            match_word(&self.terms, &mut best, index, word);
        }
        let start = best.first().copied().flatten()?.1;
        let score = best
            .into_iter()
            .try_fold(0, |sum, hit| Some(sum + hit?.0))?;
        Some((score, start))
    }
}

fn match_word(terms: &[String], best: &mut [Option<(usize, usize)>], index: usize, word: &str) {
    let word = word.to_lowercase();
    for (term, hit) in terms.iter().zip(best) {
        if let Some(score) = word_score(&word, term)
            && hit.is_none_or(|(old, _)| score < old)
        {
            *hit = Some((score, index));
        }
    }
}

fn word_score(word: &str, term: &str) -> Option<usize> {
    if word.contains(term) {
        return Some(0);
    }
    let mut letters = word.chars();
    term.chars().try_fold(0, |sum, c| {
        Some(sum + letters.position(|letter| letter == c)?)
    })
}

fn excerpt(body: &str, word: usize) -> String {
    const MAX_CHARS: usize = 96;
    body.split_whitespace()
        .skip(word)
        .flat_map(|s| s.chars().chain([' ']))
        .take(MAX_CHARS)
        .collect::<String>()
        .trim_end()
        .to_owned()
}
