//! 双拼主列表的英文单词补全。中文完成调频后只插入候选，不重新排名原列表。
use crate::coordinator::{Coordinator, State, now_unix_secs};
use crate::handle_candidate::pinyin_head_word_outranks_english;
use std::collections::{HashMap, HashSet};
use wind_candidate::{Candidate, CandidateSource, effective_consumed, is_pinyin_exact_tier};
use wind_engine::english_merge::{max_count_or_default, min_length_or_default};
use wind_engine::freq_rerank::visible_choice_points;
use wind_engine::manager::{ENGLISH_SCHEMA, PINYIN_DATA_SCHEMA, PromotePrefix};

pub(crate) fn is_completion(c: &Candidate) -> bool {
    c.source == CandidateSource::English && c.is_prefix && !c.is_partial && !c.is_phrase
}

// 固定页长的列表不能在中间留空。原候选不足一页时，把第二条补全作为下一页的起点。
// 不截断候选，也不造占位项。显示、翻页、数字选词都从 page_size 取同一页长。
pub(crate) fn page_size(list: &[Candidate], configured: usize) -> usize {
    list.iter()
        .take(configured)
        .enumerate()
        .filter(|(_, c)| is_completion(c))
        .nth(1)
        .map_or(configured, |(i, _)| i)
}

fn literal_word(c: &Candidate, input: &str) -> bool {
    c.source == CandidateSource::English
        && !c.is_partial
        && !c.is_phrase
        && !c.is_command
        && !c.is_group
        && c.code.len() > input.len()
        && c.code.starts_with(input)
        && c.code.bytes().all(|ch| ch.is_ascii_alphabetic())
        && c.code.eq_ignore_ascii_case(&c.text)
}

struct Word {
    cand: Candidate,
    votes: u32,
    history: f64,
    preferred: bool,
    prefer_over_segments: bool,
}

impl Word {
    fn score(&self, typed: usize) -> f64 {
        // 量纲仅限英文内部。按完成比例折减词典分，保留低权重或零权重的用户词。
        let coverage = typed as f64 / self.cand.code.len() as f64;
        coverage * (1.0 + f64::from(self.cand.weight.max(0)).ln_1p()) + self.history
    }
}

impl Coordinator {
    pub(crate) fn add_english_completions(
        &self,
        state: &State,
        list: &mut Vec<Candidate>,
        positions: (usize, usize),
    ) {
        let raw = &state.input_buffer;
        if state.active.is_some()
            || !state.committed_segs.is_empty()
            || !(3..=64).contains(&raw.len())
            || !raw.bytes().all(|b| b.is_ascii_alphabetic())
            || !self.engine_mgr.mixed_input_enabled()
            || self.effective_single_char(state)
        {
            return;
        }
        let config = self.engine_mgr.pinyin_settings();
        let merge = &config.english_merge;
        if raw.len() < min_length_or_default(merge.min_length) {
            return;
        }
        let input = raw.to_ascii_lowercase();
        let mut hits = self.engine_mgr.english_word_completions(&input);
        if hits.is_empty() {
            return;
        }
        // 没有拼音解时，引擎只回退五条，可能全是混合词。仍查完整前缀，已有的
        // 字面补全也参加同一轮排名。整词、快捷短语和分段入口保留各自的消费语义。
        let present: HashSet<_> = list
            .iter()
            .filter(|c| !literal_word(c, &input))
            .map(|c| c.text.as_str())
            .collect();
        hits.retain(|c| literal_word(c, &input) && !present.contains(c.text.as_str()));
        if hits.is_empty() {
            return;
        }
        self.mark_common(&mut hits);
        self.run_passes(
            state,
            &mut hits,
            crate::postprocess::profile::MAIN_PRE,
            &crate::postprocess::PassCtx {
                owner: None,
                freq_code: Some(raw),
                shadow_code: None,
            },
        );
        let settings = self.engine_mgr.freq_settings();
        let mut choices = HashMap::new();
        let mut history = HashMap::new();
        if settings.enabled
            && settings.promote_prefix != PromotePrefix::None
            && let Some(store) = &self.store
        {
            if let Some(scope) = self
                .engine_mgr
                .preference_scope(&self.engine_mgr.active_schema_id(), &input)
            {
                choices = store.choices(&scope);
            }
            // 同一选择可能记在两个方案，以较强的一份为准。只批查当前前缀，不枚举用户历史。
            let mut keys = Vec::new();
            for c in &hits {
                if !settings.promote_prefix.allows(c.freq_text())
                    || settings.excluded_from_freq(c.freq_text())
                {
                    continue;
                }
                for schema in [PINYIN_DATA_SCHEMA, ENGLISH_SCHEMA] {
                    keys.push((schema.to_owned(), c.code.clone(), c.freq_text().to_owned()));
                    if settings.english_code_by_input {
                        keys.push((schema.to_owned(), input.clone(), c.freq_text().to_owned()));
                    }
                }
            }
            let now = now_unix_secs();
            let profile = self.engine_mgr.english_freq_profile();
            let records = store.get_freq_batch(&keys).unwrap_or_default();
            for ((_, _, text), rec) in keys.into_iter().zip(records) {
                if let Some(rec) = rec.filter(|r| r.count > 0) {
                    let strength = f64::from(rec.count).ln_1p()
                        * (0.5 + 0.5 * profile.decay_factor(&rec, now));
                    let old = history.entry(text).or_insert(0.0_f64);
                    *old = old.max(strength);
                }
            }
        }
        let words = rank(hits, input.len(), &history, &choices);
        insert(
            list,
            words,
            &input,
            self.per_page(state.active),
            positions,
            max_count_or_default(merge.max_count),
        );
    }
}

fn rank(
    hits: Vec<Candidate>,
    typed: usize,
    history: &HashMap<String, f64>,
    choices: &HashMap<String, u32>,
) -> Vec<Word> {
    let best = choices.values().copied().max().unwrap_or(0);
    let sole_leader = best > 0 && choices.values().filter(|&&n| n == best).count() == 1;
    // 三键门槛会隐藏陌生词，展示时只剩一项不代表此前缀唯一。
    let unique = hits.len() == 1;
    let mut words = Vec::new();
    for mut cand in hits {
        let usage = history.get(cand.freq_text()).copied().unwrap_or(0.0);
        // 三键歧义大；四键起即使没有任何历史也能查词。
        if typed == 3 && usage == 0.0 {
            continue;
        }
        let points = choices.get(cand.freq_text()).copied().unwrap_or(0);
        let leads = sole_leader && points == best;
        let votes = if usage > 0.0 {
            visible_choice_points(points, best)
        } else {
            0
        };
        cand.is_prefix = true;
        cand.is_exact_code = false;
        cand.consumed_length = typed;
        words.push(Word {
            cand,
            votes,
            history: usage,
            preferred: leads && votes >= 2,
            prefer_over_segments: unique && usage > 0.0 && (best == 0 || leads),
        });
    }
    words.sort_by(|a, b| {
        b.votes
            .cmp(&a.votes)
            .then_with(|| (b.history > 0.0).cmp(&(a.history > 0.0)))
            .then_with(|| b.score(typed).total_cmp(&a.score(typed)))
    });
    words
}

fn insert(
    list: &mut Vec<Candidate>,
    words: Vec<Word>,
    input: &str,
    page: usize,
    positions: (usize, usize),
    max_english: usize,
) {
    let Some(first) = words.first() else {
        return;
    };
    // 仅接管本轮确实能补出的词，保留原回退中的其他候选。原来首位就是英文
    // 补全时，不能因为抽出重排而把它让给后面的词组。
    let replacing = |c: &Candidate| {
        literal_word(c, input) && words.iter().any(|w| w.cand.text == c.text)
    };
    let fallback_first = list.first().is_some_and(replacing);
    list.retain(|c| !replacing(c));
    let pinned = list
        .iter()
        .take_while(|c| c.is_phrase || c.is_command)
        .count();
    let exact = |c: &Candidate| {
        c.source == CandidateSource::English && !c.is_partial && c.code.eq_ignore_ascii_case(input)
    };
    let exact_count = list.iter().take(page).filter(|c| exact(c)).count();
    let mut slot = if fallback_first {
        0
    } else if first.votes > 0 {
        // 越过能用完整串的首选仍须同码主动改选。
        positions
            .0
            .saturating_sub(1)
            .max(usize::from(!first.preferred))
    } else {
        let lead = list
            .iter()
            .take_while(|c| {
                c.is_phrase
                    || c.is_command
                    || exact(c)
                    || (is_pinyin_exact_tier(c, input.len())
                        && pinyin_head_word_outranks_english(c))
            })
            .count();
        let after_exact = list.iter().rposition(exact).map_or(0, |i| i + 1);
        let remaining = first.cand.code.len() - input.len();
        // 匹配越多、未输入部分越长，越靠近页尾。整词和中文首选先展示。
        let ambiguity = words.len().ilog2() as usize;
        let suggested = (remaining + ambiguity).min(page.saturating_sub(1));
        suggested
            .max(1)
            .max(lead)
            .max(after_exact)
            .max(positions.1.saturating_sub(1))
    };
    if first.prefer_over_segments {
        // 只越过选完还留余码的尾段，不打乱原列表。与已学会的补全共用单词位次下限。
        // 选段以实际消费键数为准，不能从拼音长度、字数或 is_partial 推断。
        let after_whole = list
            .iter()
            .rposition(|c| {
                c.is_phrase
                    || c.is_command
                    || c.is_group
                    || effective_consumed(c, input.len()) >= input.len()
            })
            .map_or(0, |i| i + 1);
        slot = slot.min(after_whole.max(positions.0.saturating_sub(1)));
    }
    if exact_count >= max_english {
        slot = slot.max(page);
    }
    slot = slot.max(pinned).min(list.len());
    let mut it = words.into_iter().map(|w| w.cand);
    list.insert(slot, it.next().unwrap());
    // 续页靠前给查词入口，其余原候选按原序穿插，避免热门前缀把中文整页隔开。
    let start = page.max(slot + 1).min(list.len());
    if it.len() == 0 {
        return;
    }
    let mut tail = list.split_off(start).into_iter();
    let quota = max_english.min(page.saturating_sub(1).max(1));
    while it.len() > 0 && tail.len() > 0 {
        list.extend(it.by_ref().take(quota));
        list.extend(tail.by_ref().take(page.saturating_sub(quota).max(1)));
    }
    list.extend(tail);
    list.extend(it);
}

#[cfg(test)]
#[path = "english_completion_tests.rs"]
mod tests;
