//! 已完成音节的模糊展开与残码补全共用规范码，候选仍处于所打码域。

use super::*;
use wind_dict::cached::DictHit;

pub(super) struct PrefixHit {
    pub hit: DictHit,
    pub is_fuzzy: bool,
    pub learn_code: Option<(String, u64)>,
}

impl PinyinEngine {
    pub(super) fn prefix_with_fuzzy(
        &self,
        query: &str,
        syllables: &[String],
        fixed: bool,
        closed_initial: bool,
        limit: usize,
        cap: u32,
    ) -> Vec<PrefixHit> {
        let completed_len: usize = syllables.iter().map(String::len).sum();
        let scan = |prefix: &str, completed: usize| {
            if closed_initial {
                let mut hits = Vec::new();
                for vowel in ["a", "e", "i", "o", "u"] {
                    hits.extend(self.dict.search_prefix_with_boundary_syllable_capped(
                        &format!("{prefix}{vowel}"),
                        limit,
                        cap,
                        completed,
                    ));
                }
                hits.sort_by_key(|h| std::cmp::Reverse(h.weight));
                hits.truncate(limit);
                hits
            } else {
                self.dict
                    .search_prefix_with_boundary_syllable_capped(prefix, limit, cap, completed)
            }
        };
        let mut out: Vec<_> = scan(query, completed_len)
            .into_iter()
            .map(|hit| PrefixHit {
                hit,
                is_fuzzy: false,
                learn_code: None,
            })
            .collect();
        // 只展开已完成音节。残码仍是前缀约束，不能把它冒充一个完整音节交给 fuzzy_spans。
        if completed_len == 0 || completed_len == query.len() {
            return out;
        }
        let completed = &query[..completed_len];
        let mut seen: HashSet<_> = out.iter().map(|h| h.hit.text.clone()).collect();
        for (variant, shapes) in self.fuzzy_codes(
            completed,
            syllables,
            fixed,
            &self.fuzzy_config,
            false,
            &|v| self.dict.has_longer_code(v),
        ) {
            let prefix = format!("{variant}{}", &query[completed_len..]);
            for mut hit in scan(&prefix, variant.len()) {
                let boundary = effective_boundary(&hit.code, hit.boundary, &self.trie);
                // 词条后半部不参与变体切分比较；但前半部必须与转换出的完整音节逐段一致。
                let mask = if variant.len() < 64 {
                    (1u64 << variant.len()) - 1
                } else {
                    u64::MAX
                };
                let Some((edits, typed)) = fuzzy_shape_edits(&shapes, boundary & mask) else {
                    continue;
                };
                if !seen.insert(hit.text.clone()) {
                    continue;
                }
                let canonical = (hit.code.clone(), hit.boundary);
                // 与精确模糊召回同样保留所打码域，避免 s→sh 改变码长后，后面的边界闸门
                // 把已通过词库校验的补全再次删除。规范码只供学习，不写回模糊码。
                hit.code = format!("{completed}{}", &hit.code[variant.len()..]);
                let tail = boundary.checked_shr(variant.len() as u32).unwrap_or(0);
                hit.boundary = typed | tail.checked_shl(completed_len as u32).unwrap_or(0);
                hit.weight = fuzzy_penalized(hit.weight, self.fuzzy_config.penalty_edits(edits));
                out.push(PrefixHit {
                    hit,
                    is_fuzzy: edits > 0,
                    learn_code: Some(canonical),
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pinyin::shuangpin::Layout;
    use wind_dict::codetable::CodetableDict;

    fn engine(tag: &str, fuzzy: bool, spaced: bool) -> PinyinEngine {
        let path = std::env::temp_dir().join(format!(
            "wind_prefix_fuzzy_{}_{}.dict.yaml",
            std::process::id(),
            tag,
        ));
        let word_row = if spaced {
            "杀戮尖塔\tsha lu jian ta\t1000\n"
        } else {
            ""
        };
        std::fs::write(&path, format!(
            "---\nname: test\n...\n{word_row}你好\tni hao\t900\n散\tsan\t800\n山\tshan\t700\n深蓝\tshen lan\t600\n",
        )).unwrap();
        let mut dict = CodetableDict::load(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        if !spaced {
            // 音节库内的无空格 YAML 码表示“单音节”（boundary=1），不是缺失边界。
            // 从已有的扁平码导入入口构造真正 boundary=0 的旧数据。
            dict.merge_single("shalujianta".into(), "杀戮尖塔".into(), 1000, 0);
        }
        let layout = Layout::from_toml_str(include_str!(
            "../../../../../data/schemas/shuangpin/xiaohe.toml"
        ))
        .unwrap();
        let fz = FuzzyConfig {
            sh_s: fuzzy,
            ..Default::default()
        };
        let mut converter = ShuangpinConverter::new(layout);
        converter.set_fuzzy(&fz);
        PinyinEngine::new(Config::default(), CachedDict::Memory(dict))
            .with_shuangpin(converter)
            .with_fuzzy(fz)
    }

    #[test]
    fn shuangpin_trailing_partial_recalls_canonical_word_with_fuzzy_switch() {
        for fuzzy in [false, true] {
            let eng = engine(if fuzzy { "on" } else { "off" }, fuzzy, true);
            for raw in [false, true] {
                for input in ["salujmt", "ualujmt", "salujmta", "ualujmta"] {
                    let result = eng
                        .convert_with_opts(
                            input,
                            30,
                            ConvertOptions {
                                sp_raw_lattice: raw,
                                ..Default::default()
                            },
                        )
                        .unwrap();
                    let hit = result.candidates.iter().find(|c| c.text == "杀戮尖塔");
                    let expected = fuzzy || input.starts_with('u');
                    assert_eq!(hit.is_some(), expected, "{input}, fuzzy={fuzzy}, raw={raw}");
                    if let Some(hit) = hit {
                        assert_eq!(hit.consumed_length, input.len(), "{input}");
                        let canonical = hit
                            .meta
                            .learn_code
                            .as_ref()
                            .map(|(code, _)| code.as_str())
                            .unwrap_or(&hit.code);
                        assert_eq!(
                            canonical, "shalujianta",
                            "规范读音应跨四种键序一致：{input}"
                        );
                        if input.starts_with('s') {
                            assert_eq!(
                                hit.meta.learn_code.as_ref().map(|c| c.0.as_str()),
                                Some("shalujianta")
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn fuzzy_prefix_keeps_typed_boundaries_and_canonical_learning_code() {
        let eng = engine("metadata", true, true);
        let syllables = vec!["sa".into(), "lu".into(), "jian".into()];
        let hits = eng.prefix_with_fuzzy("salujiant", &syllables, true, false, 30, 4);
        let hit = hits.iter().find(|h| h.hit.text == "杀戮尖塔").unwrap();
        assert!(hit.is_fuzzy);
        assert_eq!(hit.hit.code, "salujianta");
        assert_eq!(hit.hit.boundary, (1 << 0) | (1 << 2) | (1 << 4) | (1 << 8));
        assert_eq!(
            hit.learn_code,
            Some((
                "shalujianta".into(),
                (1 << 0) | (1 << 3) | (1 << 5) | (1 << 9)
            ))
        );
    }

    #[test]
    fn legacy_word_without_boundary_still_recalls_through_fuzzy_prefix() {
        let eng = engine("boundaryless", true, false);
        let stored = eng.dict.search_with_boundary("shalujianta");
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].boundary, 0, "前提：旧数据确实缺少边界");
        let result = eng.convert("salujmt", 30).unwrap();
        let hit = result
            .candidates
            .iter()
            .find(|c| c.text == "杀戮尖塔")
            .unwrap();
        assert_eq!(hit.meta.learn_code, Some(("shalujianta".into(), 0)));
        assert_eq!(hit.consumed_length, 7);
    }

    #[test]
    fn declared_single_syllable_word_does_not_bypass_fuzzy_prefix_boundaries() {
        let mut eng = engine("wrong_boundary", true, true);
        let path = std::env::temp_dir().join(format!(
            "wind_prefix_wrong_boundary_{}.dict.yaml",
            std::process::id(),
        ));
        std::fs::write(
            &path,
            "---\nname: test\n...\n杀戮尖塔\tshalujianta\t1000\n你好\tni hao\t900\n",
        )
        .unwrap();
        eng.dict = CachedDict::Memory(CodetableDict::load(&path).unwrap());
        std::fs::remove_file(&path).unwrap();
        assert_eq!(eng.dict.search_with_boundary("shalujianta")[0].boundary, 1);
        let syllables = vec!["sa".into(), "lu".into(), "jian".into()];
        let hits = eng.prefix_with_fuzzy("salujiant", &syllables, true, false, 30, 4);
        assert!(!hits.iter().any(|h| h.hit.text == "杀戮尖塔"));
    }

    #[test]
    fn exact_chinese_and_closed_initials_still_work() {
        let eng = engine("closed", false, true);
        assert_eq!(eng.convert("nihc", 10).unwrap().candidates[0].text, "你好");
        let result = eng.convert("s", 30).unwrap();
        assert!(result.candidates.iter().any(|c| c.text == "散"));
        assert!(!result.candidates.iter().any(|c| c.text == "山"));
        let result = engine("open", true, true).convert("s", 30).unwrap();
        assert!(result.candidates.iter().any(|c| c.text == "山"));
    }

    #[test]
    fn fuzzy_partial_recall_is_not_specific_to_four_syllable_words() {
        for fuzzy in [false, true] {
            let eng = engine(if fuzzy { "two_on" } else { "two_off" }, fuzzy, true);
            let result = eng.convert("sfl", 30).unwrap();
            assert_eq!(result.candidates.iter().any(|c| c.text == "深蓝"), fuzzy);
        }
    }
}
