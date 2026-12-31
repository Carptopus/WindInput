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
    used: bool,
    score: f64,
    preferred: bool,
    prefer_over_segments: bool,
}

// 名次表未收录的技术词也有拼写证据。按词典原文识别驼峰词的分界，
// 在分界处计入已拼完的词段，仍用整词完成比例区分剩余长度。无需按 Shift。
fn spelling_score(c: &Candidate, typed: usize) -> f64 {
    let weight = f64::from(c.weight.max(0));
    let frequency = weight / (weight + f64::from(wind_dict::freq_rank::RANK_WEIGHT_MAX));
    let text = c.text.as_bytes();
    let completion = typed as f64 / c.code.len() as f64;
    let boundary = text[typed - 1].is_ascii_lowercase() && text[typed].is_ascii_uppercase();
    let spelling = if boundary {
        1.0 + completion / 2.0
    } else {
        completion
    };
    spelling + frequency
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
    // 三键仍按过滤前的歧义判断，四键起才开放陌生词和多解前移。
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
            score: spelling_score(&cand, typed) + usage,
            cand,
            votes,
            used: usage > 0.0,
            preferred: leads && votes >= 2,
            prefer_over_segments: (typed >= 4 || unique) && (best == 0 || leads),
        });
    }
    words.sort_by(|a, b| {
        b.votes
            .cmp(&a.votes)
            .then_with(|| b.used.cmp(&a.used))
            .then_with(|| b.score.total_cmp(&a.score))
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
    let replacing =
        |c: &Candidate| literal_word(c, input) && words.iter().any(|w| w.cand.text == c.text);
    let fallback_first = list.first().is_some_and(replacing);
    list.retain(|c| !replacing(c));
    let pinned = list
        .iter()
        .take_while(|c| c.is_phrase || c.is_command || c.is_group)
        .count();
    let exact = |c: &Candidate| {
        c.source == CandidateSource::English
            && !c.is_partial
            && c.code.eq_ignore_ascii_case(input)
            && c.text.eq_ignore_ascii_case(input)
    };
    let exact_count = list.iter().take(page).filter(|c| exact(c)).count();
    let after_exact = list.iter().rposition(exact).map_or(0, |i| i + 1);
    // 完整单词占一个位置，但它本身不能证明有完整中文解。只要有一条整串
    // 中文、形码或混合词，保持原有混入策略。未标消费长度按整串处理。
    let whole = |c: &Candidate| {
        c.is_phrase
            || c.is_command
            || c.is_group
            || c.is_direct_aux
            || effective_consumed(c, input.len()) >= input.len()
    };
    // 按输入覆盖分配名额。选过完整单词只影响谁排第一，不应挤走其他补全。
    let expand = input.len() >= 4 && !list.iter().any(|c| !exact(c) && whole(c));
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
    if expand || (first.prefer_over_segments && first.used && words.len() == 1) {
        // 只越过选完还留余码的尾段，不打乱原列表。与已学会的补全共用单词位次下限。
        // 选段以实际消费键数为准，不能从拼音长度、字数或 is_partial 推断。
        let after_whole = list.iter().rposition(whole).map_or(0, |i| i + 1);
        let floor = positions
            .0
            .saturating_sub(1)
            .max(usize::from(!first.prefer_over_segments));
        slot = slot.min(after_whole.max(floor));
    }
    if !expand && exact_count >= max_english {
        slot = slot.max(page);
    }
    slot = slot.max(pinned).min(list.len());
    // 余码占比越高，留给英文查词的位置越多。至少留一个分段入口；
    // 没有分段候选时可填满整页。完整英文优先占用首页名额。
    let quota = if expand {
        let consumed = list
            .iter()
            .filter(|c| !exact(c))
            .map(|c| effective_consumed(c, input.len()))
            .max()
            .unwrap_or(0);
        let reserve = (page.saturating_sub(max_english) * consumed / input.len())
            .max(usize::from(consumed > 0));
        page.saturating_sub(reserve).max(1)
    } else {
        max_english
    };
    let count = if expand {
        quota
            .saturating_sub(exact_count)
            .min(page.saturating_sub(slot))
            .max(1)
    } else {
        1
    };
    let mut it = words.into_iter().map(|w| w.cand);
    let take = count.min(it.len());
    // 只有明确胜出的那个补全可以越过完整单词，余下补全不继承它的偏好。
    list.insert(slot, it.next().unwrap());
    let rest = (slot + 1).max(after_exact + 1);
    list.splice(rest..rest, it.by_ref().take(take - 1));
    // 续页靠前给查词入口，其余原候选按原序穿插，避免热门前缀把中文整页隔开。
    let start = page.max(slot + take).min(list.len());
    if it.len() == 0 {
        return;
    }
    let mut tail = list.split_off(start).into_iter();
    let quota = quota.min(page.saturating_sub(1).max(1));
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
