//! Existing mixed words are read through the shared English engine, never a dictionary scan.
use super::EngineManager;
use crate::engine::Engine;
use std::collections::{HashMap, HashSet};
use wind_candidate::{Candidate, CandidateSource};

const EXACT_LIMIT: usize = 64;
const SEARCH_BUDGET: usize = 512;
const RESULT_LIMIT: usize = 64;

impl EngineManager {
    /// Mixed-word lookup/segmentation applies only to a 26-key shuangpin session with English enabled.
    pub fn mixed_input_enabled(&self) -> bool {
        self.pinyin_is_shuangpin()
            && self.active_keypad().is_none()
            && self.active_engine().is_some_and(|active| {
                self.english_merge_cfg(&active)
                    .is_some_and(|cfg| cfg.enable)
            })
    }

    /// 单词补全只给主候选列表。不能送进分段器，否则未输入的字母也会成为混输边界。
    pub fn english_word_completions(&self, input: &str) -> Vec<Candidate> {
        let Some(english) = self.shared_english_engine() else {
            return Vec::new();
        };
        let query = input.to_ascii_lowercase();
        if !english.has_longer_code(&query) {
            return Vec::new();
        }
        // 按前缀走已启用词典的索引。首页名额不能作为查询上限，否则个人常用词可能被提前截掉。
        self.convert_unblocked(
            english.as_ref(),
            super::ENGLISH_SCHEMA,
            &query,
            crate::engine::CANDIDATE_LIMIT_CAP,
        )
        .unwrap_or_default()
        .candidates
    }

    /// A complete existing English segment; completion is deliberately not accepted here.
    pub fn mixed_english_segment(&self, code: &str) -> Option<Candidate> {
        if !self.mixed_input_enabled() || code.is_empty() || !code.is_ascii() {
            return None;
        }
        let english = self.shared_english_engine()?;
        english_segment(english.as_ref(), code)
    }

    /// Admit punctuation only when an existing English term explains the next symbol.
    pub fn mixed_symbol_continuation(&self, buffer: &str, ch: char) -> bool {
        if !symbol_buffer_valid(buffer, ch) || !self.mixed_input_enabled() {
            return false;
        }
        self.shared_english_engine()
            .is_some_and(|english| symbol_continuation(english.as_ref(), buffer, ch))
    }

    /// Recall existing mixed words, including a complete word consuming only an input prefix.
    /// Dictionary aliases remain valid. Only complete Han syllables may take fuzzy edges.
    pub fn mixed_lookup(&self, input: &str) -> Vec<Candidate> {
        if !(3..=64).contains(&input.len()) || !input.is_ascii() || !self.mixed_input_enabled() {
            return Vec::new();
        }
        let Some(english) = self.shared_english_engine() else {
            return Vec::new();
        };
        let Some(reverse) = self.shuangpin_reverse() else {
            return Vec::new();
        };
        let Some(pinyin) = self.active_engine() else {
            return Vec::new();
        };
        let query = input.to_ascii_lowercase();
        let alternatives = fuzzy_pair_alternatives(&query, pinyin.as_ref(), &reverse);
        search_existing(english.as_ref(), &query, &alternatives)
    }
}

fn fuzzy_pair_alternatives(
    query: &str,
    pinyin: &dyn Engine,
    reverse: &crate::pinyin::shuangpin::ShuangpinReverse,
) -> Vec<Vec<String>> {
    // Compute once per position, not per search path. The converter can already
    // resolve an invalid literal syllable via an enabled fuzzy initial (zl ->
    // zhuang). Its resolved syllable must itself be re-encoded (zhuang -> vl);
    // fuzzy_siblings excludes that syllable and filters the invalid zuang back out.
    let mut alternatives = vec![Vec::new(); query.len()];
    for i in 0..query.len().saturating_sub(1) {
        let pair = &query[i..i + 2];
        for (syllable, start, end) in pinyin.shuangpin_units(pair) {
            if start != 0 || end != 2 {
                continue;
            }
            let siblings = pinyin.fuzzy_siblings(&syllable);
            for reading in std::iter::once(syllable).chain(siblings) {
                if let Some(keys) = reverse.encode(&reading) {
                    let keys = String::from_utf8_lossy(&keys).into_owned();
                    if keys != pair && !alternatives[i].contains(&keys) {
                        alternatives[i].push(keys);
                    }
                }
            }
        }
    }
    alternatives
}

fn exact_candidates(engine: &dyn Engine, query: &str) -> Vec<Candidate> {
    if !engine.has_full_input_match(query) {
        return Vec::new();
    }
    engine
        .convert(query, EXACT_LIMIT)
        .map(|r| {
            r.candidates
                .into_iter()
                .filter(|c| c.code.eq_ignore_ascii_case(query))
                .collect()
        })
        .unwrap_or_default()
}

// The bundled dictionary spells C++/C# as Cpp/Csharp. An alias is only accepted
// when the returned literal text explains the requested symbols.
fn symbol_alias(code: &str) -> Option<String> {
    if !code.contains(['+', '#']) {
        return None;
    }
    Some(
        code.to_ascii_lowercase()
            .replace('+', "p")
            .replace('#', "sharp"),
    )
}

fn english_segment(engine: &dyn Engine, code: &str) -> Option<Candidate> {
    let query = code.to_ascii_lowercase();
    let mut hits = exact_candidates(engine, &query);
    if let Some(alias) = symbol_alias(&query) {
        hits.extend(
            exact_candidates(engine, &alias)
                .into_iter()
                .filter(|c| c.text.eq_ignore_ascii_case(code)),
        );
    }
    hits.into_iter()
        .find(|c| {
            c.text.chars().any(|ch| ch.is_ascii_alphabetic())
                && c.text
                    .chars()
                    .all(|ch| ch.is_ascii() && !ch.is_ascii_whitespace())
        })
        .map(|mut c| {
            c.source = CandidateSource::English;
            c.code = code.to_string();
            c.consumed_length = code.len();
            c
        })
}

fn symbol_buffer_valid(buffer: &str, ch: char) -> bool {
    matches!(ch, '+' | '#' | '.')
        && (1..64).contains(&buffer.len())
        && buffer.as_bytes()[0].is_ascii_alphabetic()
        && buffer
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'#' | b'.' | b'_' | b'-'))
}

fn symbol_continuation(engine: &dyn Engine, buffer: &str, ch: char) -> bool {
    if !symbol_buffer_valid(buffer, ch) {
        return false;
    }
    let next = format!("{}{ch}", buffer.to_ascii_lowercase());
    let mut queries = vec![next.clone()];
    if let Some(alias) = symbol_alias(&next) {
        queries.push(alias);
    }
    queries.into_iter().any(|query| {
        engine.convert(&query, EXACT_LIMIT).is_ok_and(|r| {
            r.candidates.into_iter().any(|c| {
                // cp also matches ordinary words; a matching alias alone proves nothing.
                let text = c.text.to_ascii_lowercase();
                text.starts_with(&next)
                    && c.text
                        .chars()
                        .all(|ch| ch.is_ascii() && !ch.is_ascii_whitespace())
                    && !web_address_like(&text)
            })
        })
    })
}

fn web_address_like(text: &str) -> bool {
    text.starts_with("www.")
        || text.contains(['/', '\\', ':', '@'])
        || text.rsplit_once('.').is_some_and(|(_, suffix)| {
            // Ambiguous dot terms with common host suffixes remain ordinary punctuation.
            matches!(
                suffix,
                "com"
                    | "org"
                    | "net"
                    | "edu"
                    | "gov"
                    | "mil"
                    | "int"
                    | "cn"
                    | "uk"
                    | "de"
                    | "jp"
                    | "io"
                    | "ai"
                    | "dev"
                    | "app"
                    | "co"
                    | "me"
                    | "info"
                    | "biz"
            )
        })
}

#[derive(Clone)]
struct State {
    code: String,
    fuzzy_pairs: Vec<usize>,
}

fn search_existing(
    engine: &dyn Engine,
    query: &str,
    alternatives: &[Vec<String>],
) -> Vec<Candidate> {
    let mut found = Vec::new();
    // Reserve the literal whole-word lookup before the bounded search: long exact words
    // must not lose to many speculative fuzzy interpretations of earlier English letters.
    collect_hits(engine, query, query, &[], &mut found);
    let mut stack = vec![State {
        code: String::new(),
        fuzzy_pairs: Vec::new(),
    }];
    let mut seen = HashSet::new();
    let mut probes = 0;
    while let Some(state) = stack.pop() {
        if probes >= SEARCH_BUDGET {
            break;
        }
        if !seen.insert((state.code.clone(), state.fuzzy_pairs.clone())) {
            continue;
        }
        probes += 1;
        let i = state.code.len();
        if i > 0 {
            if i >= 3 && (i < query.len() || !state.fuzzy_pairs.is_empty()) {
                collect_hits(engine, &state.code, query, &state.fuzzy_pairs, &mut found);
            }
            if i == query.len() {
                continue;
            }
            if !engine.has_longer_code(&state.code) {
                continue;
            }
        }
        if i >= query.len() {
            continue;
        }
        if i + 2 <= query.len() {
            for pair in &alternatives[i] {
                let mut next = state.clone();
                next.code.push_str(pair);
                next.fuzzy_pairs.push(i);
                stack.push(next);
            }
        }
        let mut literal = state;
        literal.code.push(query.as_bytes()[i] as char);
        stack.push(literal);
    }
    found.sort_by(|a, b| {
        b.consumed_length
            .cmp(&a.consumed_length)
            .then(a.is_fuzzy.cmp(&b.is_fuzzy))
            .then(b.weight.cmp(&a.weight))
            .then(a.natural_order.cmp(&b.natural_order))
    });
    let mut positions: HashMap<String, usize> = HashMap::new();
    let mut result: Vec<Candidate> = Vec::new();
    for c in found {
        if let Some(&i) = positions.get(&c.text) {
            result[i].absorb_codes_from(&c);
        } else {
            positions.insert(c.text.clone(), result.len());
            result.push(c);
        }
    }
    result.truncate(RESULT_LIMIT);
    result
}

fn collect_hits(
    engine: &dyn Engine,
    code: &str,
    query: &str,
    fuzzy_pairs: &[usize],
    out: &mut Vec<Candidate>,
) {
    for mut c in exact_candidates(engine, code) {
        let Some((canonical, han)) = mixed_code(&c.text, code) else {
            continue;
        };
        // A two-key fuzzy edge straddling a Latin/Han boundary is not a Han syllable.
        if fuzzy_pairs
            .iter()
            .any(|&i| !han.get(i).copied().unwrap_or(false))
        {
            continue;
        }
        c.code = canonical.to_ascii_lowercase();
        c.source = CandidateSource::English;
        c.consumed_length = code.len();
        c.is_prefix = false;
        c.is_partial = code.len() < query.len();
        c.is_fuzzy = !fuzzy_pairs.is_empty();
        out.push(c);
    }
}

/// Align the stored code to Han runs (two keys per character) and literal English runs.
/// One non-Han run may use an arbitrary dictionary alias (htp, sjd, ...). Multiple
/// non-Han runs require their literal spelling: guessing alias boundaries could fuzzy-match English.
fn mixed_code(text: &str, code: &str) -> Option<(String, Vec<bool>)> {
    if !code.is_ascii()
        || !text.chars().any(crate::encoder::is_han)
        || !text.chars().any(|c| c.is_ascii_alphabetic())
    {
        return None;
    }
    let mut runs: Vec<(bool, String)> = Vec::new();
    for ch in text.chars() {
        let han = crate::encoder::is_han(ch);
        if !han && (!ch.is_ascii() || ch.is_ascii_whitespace()) {
            return None;
        }
        if let Some((last, s)) = runs.last_mut()
            && *last == han
        {
            s.push(ch);
        } else {
            runs.push((han, ch.to_string()));
        }
    }
    let non_han = runs.iter().filter(|(han, _)| !han).count();
    let han_keys: usize = runs
        .iter()
        .filter(|(han, _)| *han)
        .map(|(_, s)| s.chars().count() * 2)
        .sum();
    let alias_len = code.len().checked_sub(han_keys)?;
    let mut offset = 0;
    let mut mask = vec![false; code.len()];
    let mut canonical = String::new();
    for (han, run) in runs {
        let n = if han {
            run.chars().count() * 2
        } else if non_han == 1 {
            alias_len
        } else {
            run.len()
        };
        if n == 0 {
            return None;
        }
        let raw = code.get(offset..offset + n)?;
        if han {
            for start in (offset..offset + n).step_by(2) {
                mask[start] = true;
            }
            canonical.push_str(&raw.to_ascii_lowercase());
        } else if raw.eq_ignore_ascii_case(&run) {
            canonical.push_str(&run);
        } else if non_han == 1 {
            canonical.push_str(raw);
        } else {
            return None;
        }
        offset += n;
    }
    (offset == code.len()).then_some((canonical, mask))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codetable::{CodeTableEngine, CommitOptions};
    use crate::english::EnglishEngine;
    use std::sync::Arc;
    use wind_dict::cached::CachedDict;
    use wind_dict::codetable::CodetableDict;
    use wind_dict::{DictManager, SystemDictLayer};

    fn engine(entries: &[(&str, &str, i32)]) -> EnglishEngine {
        let mut dict = CodetableDict::empty();
        for (i, &(code, text, weight)) in entries.iter().enumerate() {
            dict.merge_single(code.to_string(), text.to_string(), weight, i as i32);
        }
        let manager = DictManager::new();
        manager.register_layer(Box::new(SystemDictLayer::new(
            CachedDict::Memory(dict),
            "fixture",
        )));
        EnglishEngine::new(CodeTableEngine::new(
            64,
            CommitOptions::default(),
            Arc::new(manager),
        ))
    }

    fn search(e: &dyn Engine, query: &str, pairs: &[(usize, &str)]) -> Vec<Candidate> {
        let mut alternatives = vec![Vec::new(); query.len()];
        for &(i, code) in pairs {
            alternatives[i].push(code.to_string());
        }
        search_existing(e, query, &alternatives)
    }

    fn shuangpin(
        fuzzy: crate::pinyin::fuzzy::FuzzyConfig,
    ) -> (
        crate::pinyin::PinyinEngine,
        crate::pinyin::shuangpin::ShuangpinReverse,
    ) {
        use crate::pinyin::shuangpin::{Layout, ShuangpinConverter};
        let layout = Layout::from_toml_str(include_str!(
            "../../../../../data/schemas/shuangpin/xiaohe.toml"
        ))
        .unwrap();
        let mut converter = ShuangpinConverter::new(layout);
        let reverse = converter.build_reverse();
        converter.set_fuzzy(&fuzzy);
        let engine = crate::pinyin::PinyinEngine::new(
            crate::pinyin::Config::default(),
            CachedDict::Memory(CodetableDict::empty()),
        )
        .with_fuzzy(fuzzy)
        .with_shuangpin(converter);
        (engine, reverse)
    }

    #[test]
    fn converter_resolved_fuzzy_syllable_is_reencoded_for_http_status_code() {
        let english = engine(&[("htpvltdma", "HTTP状态码", 100)]);
        let (pinyin, reverse) = shuangpin(crate::pinyin::fuzzy::FuzzyConfig {
            zh_z: true,
            ..Default::default()
        });
        assert_eq!(pinyin.shuangpin_units("zl")[0].0, "zhuang");
        assert!(
            !pinyin
                .fuzzy_siblings("zhuang")
                .iter()
                .any(|s| s == "zhuang")
        );
        let query = "htpzltdma";
        let alternatives = fuzzy_pair_alternatives(query, &pinyin, &reverse);
        assert!(alternatives[3].iter().any(|pair| pair == "vl"));
        let results = search_existing(&english, query, &alternatives);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].text, "HTTP状态码");
        assert_eq!(results[0].code, "htpvltdma");
        assert_eq!(results[0].consumed_length, query.len());
        assert!(results[0].is_fuzzy);
        assert_eq!(results[0].source, CandidateSource::English);
        let (off, off_reverse) = shuangpin(Default::default());
        assert!(
            search_existing(
                &english,
                query,
                &fuzzy_pair_alternatives(query, &off, &off_reverse)
            )
            .is_empty()
        );
        let canonical = "htpvltdma";
        let exact = search_existing(
            &english,
            canonical,
            &fuzzy_pair_alternatives(canonical, &off, &off_reverse),
        );
        assert_eq!(exact.len(), 1);
        assert!(!exact[0].is_fuzzy);
    }

    #[test]
    fn resolved_initial_partners_generalize_without_fuzzing_english() {
        let english = engine(&[
            ("apiilkz", "API窗口", 100),
            ("aiulpk", "AI双拼", 100),
            ("vlvltdma", "vl状态码", 100),
        ]);
        let (pinyin, reverse) = shuangpin(crate::pinyin::fuzzy::FuzzyConfig {
            zh_z: true,
            ch_c: true,
            sh_s: true,
            ..Default::default()
        });
        for (query, expected) in [("apiclkz", "API窗口"), ("aislpk", "AI双拼")] {
            let results = search_existing(
                &english,
                query,
                &fuzzy_pair_alternatives(query, &pinyin, &reverse),
            );
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].text, expected);
        }
        let query = "zlvltdma";
        assert!(
            search_existing(
                &english,
                query,
                &fuzzy_pair_alternatives(query, &pinyin, &reverse)
            )
            .is_empty()
        );
        let query = "vlvltdma";
        let exact = search_existing(
            &english,
            query,
            &fuzzy_pair_alternatives(query, &pinyin, &reverse),
        );
        assert_eq!(exact.len(), 1);
        assert!(!exact[0].is_fuzzy);
    }

    #[test]
    fn existing_whole_word_and_partial_prefix_with_correct_consumption() {
        let e = engine(&[
            ("githubchku", "GitHub仓库", 100),
            ("githubchkude", "GitHub仓库的", 50),
            ("github", "GitHub", 999),
        ]);
        let results = search(&e, "githubchkude", &[]);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].text, "GitHub仓库的");
        assert_eq!(results[0].consumed_length, 12);
        assert!(!results[0].is_partial);
        assert_eq!(results[1].text, "GitHub仓库");
        assert_eq!(results[1].code, "githubchku");
        assert_eq!(results[1].consumed_length, 10);
        assert!(results[1].is_partial);
        assert!(results.iter().all(|c| c.source == CandidateSource::English));
    }

    #[test]
    fn fuzzy_only_in_han_spans_and_full_literal_is_first() {
        let e = engine(&[
            ("javaueji", "Java设计", 1000),
            ("javaseji", "Java色集", 1),
            ("uavaueji", "Shava设计", 2000),
        ]);
        let results = search(&e, "javaseji", &[(0, "ua"), (4, "ue")]);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].text, "Java色集");
        assert!(!results[0].is_fuzzy);
        assert_eq!(results[1].text, "Java设计");
        assert_eq!(results[1].code, "javaueji");
        assert!(results[1].is_fuzzy);
        assert!(
            search(&e, "javaseji", &[])
                .iter()
                .all(|c| c.text != "Java设计")
        );
    }

    #[test]
    fn crossing_pair_cannot_fuzz_an_english_boundary() {
        let e = engine(&[("xue", "X设", 100)]);
        assert!(search(&e, "xse", &[(0, "xu")]).is_empty());
    }

    #[test]
    fn aliases_symbols_and_both_han_orders_are_preserved() {
        let e = engine(&[
            ("htpxkyi", "HTTP协议", 100),
            ("c++kdfa", "C++开发", 100),
            ("wcnoai", "玩弄AI", 100),
        ]);
        assert_eq!(search(&e, "htpxkyi", &[])[0].code, "htpxkyi");
        assert_eq!(search(&e, "c++kdfa", &[])[0].code, "c++kdfa");
        assert_eq!(search(&e, "wcnoai", &[])[0].code, "wcnoai");
        let (_, han) = mixed_code("Java环境AI", "javahujlai").unwrap();
        assert_eq!(
            han,
            vec![
                false, false, false, false, true, false, true, false, false, false
            ]
        );
    }

    #[test]
    fn pure_english_chinese_and_nonexistent_combinations_are_not_created() {
        let e = engine(&[
            ("github", "GitHub", 100),
            ("chku", "仓库", 100),
            ("javaueji", "Java设计", 100),
        ]);
        assert!(search(&e, "githubchku", &[]).is_empty());
        assert!(search(&e, "javaue", &[]).is_empty());
        assert!(mixed_code("GitHub", "github").is_none());
        assert!(mixed_code("设计", "ueji").is_none());
    }

    #[test]
    fn duplicate_aliases_keep_longest_consumption() {
        let e = engine(&[("htpxkyi", "HTTP协议", 100), ("httpxkyi", "HTTP协议", 100)]);
        let results = search(&e, "httpxkyide", &[]);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].consumed_length, 8);
    }

    #[test]
    fn symbols_continue_only_literal_terms_found_through_existing_aliases() {
        let e = engine(&[
            ("cpp", "C++", 100),
            ("csharp", "C#", 100),
            ("node.js", "Node.js", 100),
        ]);
        assert!(symbol_continuation(&e, "c", '+'));
        assert!(symbol_continuation(&e, "c+", '+'));
        assert!(symbol_continuation(&e, "C", '#'));
        assert!(symbol_continuation(&e, "node", '.'));
        assert!(!symbol_continuation(&e, "c++", '+'));
        assert!(!symbol_continuation(&e, "c", '.'));
        assert!(!symbol_continuation(&e, "ordinary", '+'));
        assert!(!symbol_continuation(&e, "node", '#'));
        let no_terms = engine(&[("cpp", "Cpp", 100), ("csharp", "Csharp", 100)]);
        assert!(!symbol_continuation(&no_terms, "c", '+'));
        assert!(!symbol_continuation(&no_terms, "c", '#'));
    }

    #[test]
    fn symbol_guard_leaves_urls_numeric_leads_and_other_keys_alone() {
        let e = engine(&[
            ("example.com", "example.com", 100),
            ("www.node.js", "www.node.js", 100),
            ("3d+", "3D+", 100),
        ]);
        for (buffer, ch) in [
            ("", '+'),
            ("3d", '+'),
            ("+c", '+'),
            (".node", '.'),
            ("example", '.'),
            ("www", '.'),
            ("https://node", '.'),
            ("c", '-'),
            ("c", '='),
        ] {
            assert!(!symbol_continuation(&e, buffer, ch));
        }
    }

    #[test]
    fn symbol_alias_segment_keeps_literal_code_and_dictionary_text() {
        let e = engine(&[
            ("cpp", "C++", 100),
            ("csharp", "C#", 100),
            ("node.js", "Node.js", 100),
        ]);
        for (input, text) in [("c++", "C++"), ("c#", "C#"), ("node.js", "Node.js")] {
            let hit = english_segment(&e, input).unwrap();
            assert_eq!(hit.text, text);
            assert_eq!(hit.code, input);
            assert_eq!(hit.consumed_length, input.len());
            assert_eq!(hit.source, CandidateSource::English);
        }
        assert!(english_segment(&e, "c+").is_none());
    }
}
