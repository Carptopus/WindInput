//! 只在同一次双拼组合内分段。词典命中和大小写都可提示边界，选词才确认边界。
use crate::coordinator::{Coordinator, LEARN_ADD_WEIGHT, State};
use crate::preedit_cursor::cased_or_buffer;
use wind_candidate::{Candidate, CandidateSource};
use wind_engine::{encoder::is_han, manager::ENGLISH_SCHEMA};

pub(crate) struct Choice {
    text: String,
    used: usize,
    whole: bool,
}

// 先确定未学习时的基础位置。整词随后参与调频，分段入口不参与。
pub(crate) fn rank_choices(pool: &mut [Candidate], choices: Vec<Choice>, position: usize) {
    let mut next = 0;
    for choice in choices {
        let Some(pos) = pool.iter().position(|c| {
            c.source == CandidateSource::English
                && c.text == choice.text
                && c.consumed_length == choice.used
        }) else {
            continue;
        };
        let protected = pool
            .iter()
            .take_while(|c| c.is_phrase || c.is_command)
            .count();
        let floor = if choice.whole
            && !pool.first().is_some_and(|c| {
                c.source == CandidateSource::Pinyin && !c.is_partial && !c.is_prefix && !c.is_fuzzy
            }) {
            0
        } else {
            1
        };
        let configured = if choice.whole {
            position.saturating_sub(1)
        } else {
            0
        };
        let slot = next.max(protected).max(floor).max(configured).min(pos);
        pool[slot..=pos].rotate_right(1);
        next = slot + 1;
    }
}

fn valid_code(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && s.bytes()
            .all(|b| b.is_ascii_alphabetic() || matches!(b, b'+' | b'#' | b'.'))
}

fn english_part(text: &str, code: &str, used: usize, len: usize) -> Candidate {
    Candidate {
        source: CandidateSource::English,
        text: text.into(),
        code: code.into(),
        consumed_length: used,
        is_partial: used < len,
        ..Default::default()
    }
}

impl Coordinator {
    pub(crate) fn add_mixed_candidates(
        &self,
        state: &State,
        pool: &mut Vec<Candidate>,
    ) -> Vec<Choice> {
        let mut choices = Vec::new();
        let buf = state.input_buffer.as_str();
        if state.active.is_some()
            || !(1..=64).contains(&buf.len())
            || !buf.is_ascii()
            || !self.engine_mgr.mixed_input_enabled()
        {
            return choices;
        }
        let raw = cased_or_buffer(buf, &state.input_buffer_cased);
        let after_han = state.committed_text.chars().any(is_han);
        let mut options = self.engine_mgr.mixed_lookup(buf);
        let mut splits = Vec::new();
        // 已配置分词键时允许手动界定未知单词。不占用默认的快捷选词键。
        if let Some(cut) = buf.find('\'') {
            if cut > 0 && cut + 1 < buf.len() && valid_code(&buf[..cut]) {
                splits.push((cut, cut + 1, true));
            }
        } else if valid_code(buf) {
            if after_han || buf.contains(['+', '#', '.']) {
                splits.push((
                    buf.len(),
                    buf.len(),
                    after_han
                        && (buf.len() == 1
                            || raw != buf
                            || self.engine_mgr.shuangpin_full_syllable_count(buf).is_none()),
                ));
            }
            // 没有显式边界时同时保留中文路径。只查询余码能构成双拼的切分点。
            for cut in (1..=buf.len().saturating_sub(2).min(32)).rev() {
                if self
                    .engine_mgr
                    .shuangpin_full_syllable_count(&buf[cut..])
                    .is_none()
                {
                    continue;
                }
                let upper = raw.as_bytes()[cut - 1].is_ascii_uppercase()
                    && raw.as_bytes()[cut].is_ascii_lowercase();
                let paired = cut == 2 && buf.as_bytes()[0] == buf.as_bytes()[1];
                if upper
                    || paired
                    || (cut == 1 && after_han)
                    || (cut >= 2 && self.engine_mgr.mixed_english_segment(&buf[..cut]).is_some())
                {
                    splits.push((cut, cut, upper || paired || cut == 1));
                    if splits.len() >= 3 {
                        break;
                    }
                }
            }
            // 中文在前：英文串可能令双拼分词失败，因此补入独立的中文前缀供逐段选择。
            if buf.len() >= 3 {
                for cut in (2..buf.len().min(17)).step_by(2).rev() {
                    let tail = &buf[cut..];
                    if self.engine_mgr.shuangpin_full_syllable_count(&buf[..cut]) != Some(cut / 2) {
                        continue;
                    }
                    if !(tail.len() == 1
                        || raw.as_bytes()[cut].is_ascii_uppercase()
                        || self.engine_mgr.mixed_english_segment(tail).is_some()
                        || (tail.len() % 2 == 1
                            && self
                                .engine_mgr
                                .shuangpin_full_syllable_count(&tail[1..])
                                .is_some()))
                    {
                        continue;
                    }
                    let prefix = self.engine_mgr.convert_with(
                        &self.engine_mgr.active_schema_id(),
                        &buf[..cut],
                        32,
                    );
                    for mut c in prefix.candidates {
                        if c.source == CandidateSource::Pinyin
                            && c.text.chars().count() == cut / 2
                            && !c.is_prefix
                            && !c.is_partial
                            && c.text.chars().all(is_han)
                        {
                            c.is_partial = true;
                            c.consumed_length = cut;
                            pool.push(c);
                        }
                    }
                    break;
                }
            }
        }
        // 中间有可选英文段时，整串原文留作备选，不让整串原文挡住分段入口。
        splits.sort_by_key(|&(_, used, _)| used == buf.len());
        for (cut, used, explicit) in splits {
            let code = &buf[..cut];
            let typed = &raw[..cut];
            let hit = self.engine_mgr.mixed_english_segment(code);
            let exact = hit.is_some();
            if (explicit || exact) && typed != code {
                options.push(english_part(typed, code, used, buf.len()));
            }
            if cut == 1 && after_han || cut == 2 && code.as_bytes()[0] == code.as_bytes()[1] {
                options.push(english_part(
                    &code.to_ascii_uppercase(),
                    code,
                    used,
                    buf.len(),
                ));
            }
            if let Some(mut c) = hit {
                c.consumed_length = used;
                c.is_partial = used < buf.len();
                c.is_prefix = false;
                options.push(c);
            }
            if explicit || exact {
                options.push(english_part(typed, code, used, buf.len()));
            }
        }
        for c in options {
            if self
                .blocked_words_in(ENGLISH_SCHEMA)
                .is_some_and(|b| b.contains(&c.text))
                || choices.iter().any(|x: &Choice| x.text == c.text)
            {
                continue;
            }
            choices.push(Choice {
                text: c.text.clone(),
                used: c.consumed_length,
                whole: !c.is_partial && c.text.chars().any(is_han),
            });
            // 同文的英文补全可能吞掉整个缓冲；明确切分的版本必须保留消费长度。
            pool.retain(|old| old.source != CandidateSource::English || old.text != c.text);
            pool.push(c);
        }
        choices
    }

    pub(crate) fn learn_mixed_word(&self, state: &State, explicit: bool) {
        let Some(store) = &self.store else { return };
        if state.committed_segs.len() < 2
            || self.learning_suspended()
            || !self.engine_mgr.mixed_input_enabled()
        {
            return;
        }
        let mut text = String::new();
        let mut code = String::new();
        let mut units = 0;
        for seg in &state.committed_segs {
            match seg.source {
                CandidateSource::English
                    if valid_code(&seg.code)
                        && seg.text.chars().all(|ch| {
                            is_han(ch) || ch.is_ascii_alphabetic() || matches!(ch, '+' | '#' | '.')
                        }) =>
                {
                    code.push_str(&seg.code.to_ascii_lowercase());
                    units += 1 + seg.text.chars().filter(|ch| is_han(*ch)).count();
                }
                CandidateSource::Pinyin if !seg.text.is_empty() && seg.text.chars().all(is_han) => {
                    let count = seg.text.chars().count();
                    let (py, boundary) = seg
                        .learn
                        .as_ref()
                        .map_or((seg.code.as_str(), seg.boundary), |(s, b)| (s.as_str(), *b));
                    let Some(keys) = self
                        .engine_mgr
                        .shuangpin_code_of(py, if count == 1 { 1 } else { boundary })
                        .filter(|s| s.len() == 2 * count)
                        .or_else(|| {
                            let syllables = self.engine_mgr.word_pinyin_syllables(&seg.text);
                            let parts: Vec<_> = syllables.split_whitespace().collect();
                            if parts.len() != count {
                                return None;
                            }
                            self.engine_mgr.shuangpin_code_of_syllables(&parts)
                        })
                    else {
                        return;
                    };
                    code.push_str(&keys);
                    units += count;
                }
                _ => return,
            }
            text.push_str(&seg.text);
        }
        if code.len() > 64
            || !text.chars().any(is_han)
            || !text.bytes().any(|b| b.is_ascii_alphabetic())
            || [ENGLISH_SCHEMA, "pinyin"]
                .iter()
                .any(|s| self.blocked_words_in(s).is_some_and(|b| b.contains(&text)))
        {
            return;
        }
        if let Some(entry) = self.record_freq_only(None, &code, &text, CandidateSource::English)
            && explicit
        {
            self.remember_segments(state, &entry);
        }
        let al = self.engine_mgr.auto_learn_settings();
        if !al.enabled
            || units < al.min_word_length
            || (al.max_word_length > 0 && units > al.max_word_length)
        {
            return;
        }
        let Ok(user) = store.get_user_words(ENGLISH_SCHEMA, &code) else {
            return;
        };
        if user.iter().any(|r| r.text == text) {
            return;
        }
        let Ok(temp) = store.get_temp_word(ENGLISH_SCHEMA, &code, &text) else {
            return;
        };
        if temp.is_none()
            && self
                .engine_mgr
                .mixed_lookup(&code)
                .iter()
                .any(|c| !c.is_partial && c.text == text)
        {
            return;
        }
        if let Ok(count) = store.learn_temp_word(ENGLISH_SCHEMA, &code, &text, LEARN_ADD_WEIGHT, 0)
        {
            self.maybe_promote_temp(
                store,
                ENGLISH_SCHEMA,
                &code,
                &text,
                count,
                self.engine_mgr.english_settings().auto_learn.promote_count,
            );
            self.maybe_evict_temp(store, ENGLISH_SCHEMA);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inferred_split_preserves_chinese_and_uses_only_the_chosen_prefix() {
        let mut pool = vec![
            Candidate {
                source: CandidateSource::Pinyin,
                text: "中文".into(),
                ..Default::default()
            },
            Candidate::default(),
            english_part("Java", "java", 4, 8),
        ];
        rank_choices(
            &mut pool,
            vec![Choice {
                text: "Java".into(),
                used: 4,
                whole: false,
            }],
            1,
        );
        assert_eq!(pool[0].text, "中文");
        assert_eq!(pool[1].consumed_length, 4);
        assert!(pool[1].is_partial);
        assert!(!valid_code(".net"));
        assert!(!valid_code("3d"));
        assert!(valid_code("c++"));
    }
}
