//! 2c 的尾词用所打音节切分定位，规范读音只用于学习。
//! 普通图和双拼击键图在辅码分流后共用，不能提前改变辅码路径的可达性。

use super::*;
use lattice::{PARTIAL_FINAL_PENALTY, USER_NODE_WEIGHT_CAP, is_sentence_store_word, score_node};

const WORDS_PER_START: usize = 12;

impl PinyinEngine {
    pub(super) fn add_residual_words(
        &self,
        nodes: &mut [Vec<WordNode>],
        syllables: &[String],
        partial: &str,
        raw_spans: Option<&[shuangpin::SylSpan]>,
        closed_initial: bool,
    ) {
        // 单音节 + 残码沿用 6.5c 的短输入竞争。仅在实际尾声母上查词。
        if syllables.len() < 2
            || partial.is_empty()
            || !partial.bytes().all(|b| b.is_ascii_lowercase())
        {
            return;
        }
        let end = nodes.len() - 1;
        let reachable = raw_lattice::word_reach(nodes);
        let blocked = self.blocked_words();
        let mut completed = 0;
        for i in (0..syllables.len()).rev() {
            let done = &syllables[i..];
            let count = done.len() + 1;
            completed += syllables[i].len();
            if count > self.lattice_builder.max_word_len() || completed >= 63 {
                break;
            }
            let start = match raw_spans {
                Some(spans) if i > 0 => spans[i].raw_start,
                Some(_) => 0,
                None => end - partial.len() - completed,
            };
            if !reachable[start] {
                continue;
            }
            let query = format!("{}{partial}", done.concat());
            let expected = syllables_boundary_mask(done, completed) | (1 << completed);
            let cap = count as u32;
            let mut found = Vec::new();
            let mut consider = |word: String, mask: u64, canon: (String, u64), weight: i32| {
                if mask != expected
                    || canon.1.count_ones() != cap
                    || word.chars().count() != count
                    || blocked.contains(&word)
                    || !syllable::is_full_pinyin_code(&canon.0, canon.1)
                {
                    return;
                }
                let log_prob = score_node(&word, &canon.0, weight) - PARTIAL_FINAL_PENALTY;
                let edge = WordNode {
                    start,
                    end,
                    word,
                    syl_mask: expected,
                    log_prob,
                    canon: Some(canon),
                    aux: 0,
                };
                keep_best(&mut found, edge);
            };
            for h in self.prefix_with_fuzzy(
                &query, done, true, closed_initial, WORDS_PER_START, cap,
            ) {
                let hit = h.hit;
                let canon = h.learn_code.unwrap_or((hit.code, hit.boundary));
                consider(hit.text, hit.boundary, canon, hit.weight);
            }
            if self.config.sentence_uses_user_words
                && let Some(store) = &self.store_layers
            {
                for c in self.store_prefix_with_fuzzy(
                    store, &query, done, true, closed_initial, lattice::USER_NODE_LIMIT, cap,
                ) {
                    if is_sentence_store_word(&c) {
                        let canon = c.meta.learn_code.unwrap_or((c.code, c.boundary));
                        consider(c.text, c.boundary, canon, c.weight.min(USER_NODE_WEIGHT_CAP));
                    }
                }
            }
            found.sort_by(|a, b| b.log_prob.total_cmp(&a.log_prob));
            nodes[end].extend(found.into_iter().take(WORDS_PER_START));
        }
    }
}

// 同一跨度、文字和读音可能同时来自分库和学习表。一次证据只计一次。
fn keep_best(found: &mut Vec<WordNode>, edge: WordNode) {
    if let Some(prev) = found.iter_mut().find(|n| n.word == edge.word && n.canon == edge.canon) {
        if edge.log_prob > prev.log_prob {
            *prev = edge;
        }
    } else {
        found.push(edge);
    }
}
