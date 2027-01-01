//! 原文学习共用英文临时词库。编码小写，按实际上屏的大小写分别计数。
//! 中文只认未分段的回车原文。英文方案和临时英文还接受选中的原文、空格和标点顶屏。
//! 快捷输入、切换输入模式和取消组合不在此列。

use crate::coordinator::{Coordinator, LEARN_ADD_WEIGHT, State};
use tracing::{debug, warn};
use wind_candidate::{Candidate, CandidateSource, effective_consumed};
use wind_engine::manager::{ENGLISH_SCHEMA, PINYIN_DATA_SCHEMA};

const MIN_LEN: usize = 2;
const MAX_LEN: usize = 32;

/// 显式英文模式允许带数字的词。撇号是分词语法，不能把查询式收为词条。
fn learnable(text: &str) -> bool {
    (MIN_LEN..=MAX_LEN).contains(&text.len())
        && text.bytes().all(|c| c.is_ascii_alphanumeric())
        && text.bytes().any(|c| c.is_ascii_alphabetic())
}

/// 陌生短串、完整拼音、形码和已有整词容易与中文撞码。仅有残码拼凑句不算整词。
pub(crate) fn needs_confirmation(code: &str, full_double: bool, candidates: &[Candidate]) -> bool {
    code.len() <= 3
        || full_double
        || wind_engine::pinyin::syllable::is_full_pinyin_code(code, 0)
        || candidates.iter().any(|c| {
            c.is_direct_aux
                || (c.source == CandidateSource::Pinyin
                    && !c.is_synthesized
                    && !c.is_partial
                    && !c.is_prefix
                    && effective_consumed(c, code.len()) == code.len())
        })
}

/// 补全可能按首字母投影大小写，只有打全才确认了整个写法。
pub(crate) fn projected_spelling(cand: &Candidate) -> bool {
    cand.source == CandidateSource::English
        && cand.case_source.is_some()
        && cand.is_exact_code
        && cand.code.eq_ignore_ascii_case(&cand.text)
        && learnable(&cand.text)
}

impl Coordinator {
    /// 只从主输入路回车调用，在清除前缀和写本次上屏历史之前判断。
    pub(crate) fn learn_pinyin_english_enter(&self, state: &State) {
        if state.active.is_some()
            || !state.committed_text.is_empty()
            || !state.committed_segs.is_empty()
            || !learnable(&state.input_buffer)
            || !state.input_buffer.bytes().all(|b| b.is_ascii_alphabetic())
            || self.learning_suspended()
            || self
                .commit_code_forced
                .load(std::sync::atomic::Ordering::Relaxed)
            || !self.engine_mgr.is_pinyin()
            || self.keypad_active()
            || self.effective_single_char(state)
            || !self.is_english_data_schema(ENGLISH_SCHEMA)
        {
            return;
        }
        let settings = self.engine_mgr.pinyin_settings();
        let merge = &settings.english_merge;
        if !merge.enable
            || state.input_buffer.len()
                < wind_engine::english_merge::min_length_or_default(merge.min_length)
        {
            return;
        }
        let text = self.raw_code_to_commit(state);
        if [ENGLISH_SCHEMA, PINYIN_DATA_SCHEMA]
            .iter()
            .any(|s| self.blocked_words_in(s).is_some_and(|b| b.contains(&text)))
        {
            return;
        }
        let code = text.to_ascii_lowercase();
        let hit = self.english_exact_dict_word(ENGLISH_SCHEMA, &code, &text);
        let exact = hit.as_ref().filter(|c| c.text == text);
        if exact.is_none() {
            if !self.engine_mgr.english_settings().auto_learn.enabled {
                return;
            }
            // 已知单词的新写法有词典依据。只在陌生串有歧义时才问最近的上屏历史。
            if hit.is_none()
                && needs_confirmation(
                    &code,
                    self.engine_mgr.shuangpin_full_syllable_count(&code).is_some(),
                    &state.candidates,
                )
                && !self
                    .recent_commits
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains(&text)
            {
                return;
            }
        }
        if !self.accept_english_spelling(ENGLISH_SCHEMA, &code, &text, exact) {
            return;
        }
        // 同一确认在两域各记一次，读端取较强的一份。陌生词第一次不写同码偏好。
        if let Some(entry) = self.record_freq_only(None, &code, &text, CandidateSource::English)
            && hit.is_some()
        {
            self.remember_choice(&code, &entry);
        }
        self.record_freq_only(Some(ENGLISH_SCHEMA), &code, &text, CandidateSource::English);
    }

    /// 已有词只记使用，新写法和临时词各推进一次。写入失败时不能留下无词可查的词频。
    fn accept_english_spelling(
        &self,
        schema: &str,
        code: &str,
        text: &str,
        exact: Option<&Candidate>,
    ) -> bool {
        if exact.is_some_and(|c| !c.meta.is_temp_dict || c.meta.is_user_dict) {
            return true;
        }
        let settings = self.engine_mgr.english_settings();
        if !settings.auto_learn.enabled {
            return exact.is_some();
        }
        let Some(store) = self.store.as_ref() else {
            return false;
        };
        match store.learn_temp_word(schema, code, text, LEARN_ADD_WEIGHT, 0) {
            Ok(count) => {
                debug!("english auto-learn: temp word count={count}");
                self.maybe_evict_temp(store, schema);
                self.maybe_promote_temp(
                    store,
                    schema,
                    code,
                    text,
                    count,
                    settings.auto_learn.promote_count,
                );
                true
            }
            Err(e) => {
                warn!("英文自动造词写入失败: {e}");
                false
            }
        }
    }

    /// 英文方案与临时英文的原文出口。编码相同但大小写不同的词互不推进。
    pub(crate) fn learn_english_raw(&self, schema: &str, text: &str) {
        if !self.engine_mgr.english_settings().auto_learn.enabled
            || !learnable(text)
            || self.learning_suspended()
            || !self.is_english_data_schema(schema)
            || self.blocked_words_in(schema).is_some_and(|b| b.contains(text))
        {
            return;
        }
        let code = text.to_ascii_lowercase();
        let hit = self.english_exact_dict_word(schema, &code, text);
        self.accept_english_spelling(schema, &code, text, hit.as_ref().filter(|c| c.text == text));
    }

    /// 只接管完整输入的原文格或变形格。补全的未输入部分仍按词库原词记账。
    pub(crate) fn learn_selected_spelling(
        &self,
        schema: &str,
        input: &str,
        cand: &Candidate,
    ) -> bool {
        if !learnable(&cand.text)
            || !cand.text.eq_ignore_ascii_case(input)
            || !(crate::english_candidates::is_english_head_candidate(cand, input)
                || projected_spelling(cand))
            || !self.engine_mgr.english_settings().auto_learn.enabled
        {
            return false;
        }
        self.push_commit_history_cand(cand);
        if !self.learning_suspended()
            && self.is_english_data_schema(schema)
            && !self
                .blocked_words_in(schema)
                .is_some_and(|b| b.contains(&cand.text))
        {
            let code = cand.text.to_ascii_lowercase();
            let hit = self.english_exact_dict_word(schema, &code, &cand.text);
            let exact = hit.as_ref().filter(|c| c.text == cand.text);
            if self.accept_english_spelling(schema, &code, &cand.text, exact) {
                self.record_freq_only(Some(schema), &code, &cand.text, CandidateSource::English);
            }
        }
        true
    }

    /// 临时英文的造词入口：数据归属取临英当下的英文词库方案；候选显示关着（`None`）时英文
    /// 引擎没加载、判不了「是不是词库词」，不造。
    pub(crate) fn learn_temp_english_raw(&self, state: &crate::coordinator::State, text: &str) {
        if let Some(schema) = self.overlay_engine_schema(state) {
            self.learn_english_raw(&schema, text);
        }
    }

    /// `schema` 是不是英文类方案的数据归属（自动造词的晋升阈值 / 淘汰上限据此取英文那份）。
    /// 只认已加载的引擎：英文数据只会经已加载的英文引擎写进来。
    pub(crate) fn is_english_data_schema(&self, schema: &str) -> bool {
        self.engine_mgr.loaded_engine_type(schema) == Some(wind_engine::EngineType::English)
    }
}

#[cfg(test)]
mod tests {
    use super::learnable;

    #[test]
    fn learnable_words() {
        assert!(learnable("Immortalwrt"));
        assert!(learnable("x64"));
        assert!(!learnable("a"), "单字母不造");
        assert!(!learnable("123"), "纯数字不造");
        assert!(!learnable("C++"), "带符号的码打不回来");
        assert!(!learnable("don't"), "撇号是分词语法");
        assert!(!learnable("thank you"), "含空白");
        assert!(!learnable(&"a".repeat(33)), "超长");
    }
}
