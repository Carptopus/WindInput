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
            scan_prefix(
                prefix,
                closed_initial,
                limit,
                |p| {
                    self.dict
                        .search_prefix_with_boundary_syllable_capped(p, limit, cap, completed)
                },
                |h| h.weight,
            )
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
                let Some((edits, canonical)) = self.rewrite_fuzzy_prefix(
                    completed,
                    variant.len(),
                    &shapes,
                    &mut hit.code,
                    &mut hit.boundary,
                ) else {
                    continue;
                };
                if !seen.insert(hit.text.clone()) {
                    continue;
                }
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

    /// 用户层与系统层采用同样的残码、边界与规范码口径；仅查询载体及来源元数据不同。
    #[allow(clippy::too_many_arguments)] // 与系统补全共用查询参数，额外指定 store 来源。
    pub(super) fn store_prefix_with_fuzzy(
        &self,
        store: &DictManager,
        query: &str,
        syllables: &[String],
        fixed: bool,
        closed_initial: bool,
        limit: usize,
        cap: u32,
    ) -> Vec<Candidate> {
        let completed_len: usize = syllables.iter().map(String::len).sum();
        let scan = |prefix: &str, completed: usize| {
            let mut hits = scan_prefix(
                prefix,
                closed_initial,
                limit,
                |p| store.search_prefix_capped(p, limit, cap, completed),
                |c| c.weight,
            );
            // 无边界旧数据在词库层无法裁剪；在并入同文候选前补查，免得超限词借合并提权。
            hits.retain(|c| {
                wind_dict::cached::prefix_entry_keep(
                    effective_boundary(&c.code, c.boundary, &self.trie),
                    c.code.len(),
                    cap,
                    completed,
                )
            });
            hits
        };
        let mut out = scan(query, completed_len);
        if completed_len == 0 || completed_len == query.len() || out.len() >= limit {
            return out;
        }
        let completed = &query[..completed_len];
        // 与整码 store 召回一样不借系统词库判断前缀存在性；用户独有的词不能被系统库否决。
        // fuzzy_codes 的逐层预算限制组合数；每次扫描下推 cap/边界，且总产出不超过 limit。
        for (variant, shapes) in self.fuzzy_codes(
            completed,
            syllables,
            fixed,
            &self.fuzzy_config,
            false,
            &|_| true,
        ) {
            let prefix = format!("{variant}{}", &query[completed_len..]);
            for mut c in scan(&prefix, variant.len()) {
                let Some((edits, canonical)) = self.rewrite_fuzzy_prefix(
                    completed,
                    variant.len(),
                    &shapes,
                    &mut c.code,
                    &mut c.boundary,
                ) else {
                    continue;
                };
                c.meta.store_code = Some(canonical.0.as_str().into());
                c.meta.learn_code = Some(canonical);
                c.weight = fuzzy_penalized(c.weight, self.fuzzy_config.penalty_edits(edits));
                c.is_fuzzy = edits > 0;
                if let Some(existing) = out.iter_mut().find(|h| h.text == c.text) {
                    merge_store_origin_and_code(existing, &c, true);
                    continue;
                }
                out.push(c);
                if out.len() >= limit {
                    return out;
                }
            }
        }
        out
    }

    fn rewrite_fuzzy_prefix(
        &self,
        completed: &str,
        variant_len: usize,
        shapes: &[FuzzyCodeShape],
        code: &mut String,
        boundary: &mut u64,
    ) -> Option<(usize, (String, u64))> {
        let effective = effective_boundary(code, *boundary, &self.trie);
        // 后半部不参与变体切分比较；前半部必须与转换出的完整音节逐段一致。
        let mask = 1u64
            .checked_shl(variant_len as u32)
            .map_or(u64::MAX, |bit| bit - 1);
        let (edits, typed) = fuzzy_shape_edits(shapes, effective & mask)?;
        let canonical = (code.clone(), *boundary);
        // 保留所打码域，使长度变化后仍能通过后续边界闸门；规范码只供学习和删除。
        *code = format!("{completed}{}", &code[variant_len..]);
        let tail = effective.checked_shr(variant_len as u32).unwrap_or(0);
        *boundary = typed | tail.checked_shl(completed.len() as u32).unwrap_or(0);
        Some((edits, canonical))
    }
}

/// 双拼封闭声母只补其韵母，避免 z/c/s 偷渡为 zh/ch/sh；两种词库共享此约束。
fn scan_prefix<T>(
    prefix: &str,
    closed_initial: bool,
    limit: usize,
    scan: impl Fn(&str) -> Vec<T>,
    weight: impl Fn(&T) -> i32,
) -> Vec<T> {
    if !closed_initial {
        return scan(prefix);
    }
    let mut hits: Vec<_> = ["a", "e", "i", "o", "u"]
        .into_iter()
        .flat_map(|vowel| scan(&format!("{prefix}{vowel}")))
        .collect();
    hits.sort_by_key(|h| std::cmp::Reverse(weight(h)));
    hits.truncate(limit);
    hits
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

    fn with_store_engine(
        tag: &str,
        fuzzy: bool,
        temp: bool,
        boundary: u64,
        run: impl FnOnce(PinyinEngine, Arc<wind_store::Store>),
    ) {
        let dir = std::env::temp_dir().join(format!(
            "wind_store_prefix_{}_{}",
            std::process::id(),
            tag,
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let data = {
            let store = Arc::new(wind_store::Store::open(dir.join("test.redb")).unwrap());
            let data = Arc::clone(store.runtime().data());
            if temp {
                store
                    .learn_temp_word("pinyin", "shalujianta", "杀戮尖塔", 1000, boundary)
                    .unwrap();
            } else {
                store
                    .add_user_word("pinyin", "shalujianta", "杀戮尖塔", 1000, boundary)
                    .unwrap();
            }
            let dm = DictManager::new();
            dm.register_layer(Box::new(wind_store::StoreUserLayer::new(
                store.clone(),
                "pinyin",
            )));
            dm.register_layer(Box::new(wind_store::StoreTempLayer::new(
                store.clone(),
                "pinyin",
            )));
            let mut eng = engine(tag, fuzzy, true);
            // 只允许用户/临时层召回，排除系统词、整句与简拼路径替前缀补全交出答案。
            eng.dict = CachedDict::Memory(CodetableDict::empty());
            eng.config.use_smart_compose = false;
            eng.config.enable_abbrev = false;
            run(eng.with_store_layers(Arc::new(dm)), store);
            data
        };
        // spawn_maintain 持有 UserData 的强引用，仍可能创建文件。等到测试独占，
        // 由本线程同步释放最后一个引用，再清理目录。
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while Arc::strong_count(&data) > 1 {
            assert!(std::time::Instant::now() < deadline, "test store still in use");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(data);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn store_trailing_partial_preserves_origin_canonical_code_and_switches() {
        let canonical_boundary = (1 << 0) | (1 << 3) | (1 << 5) | (1 << 9);
        for temp in [false, true] {
            for fuzzy in [false, true] {
                for boundary in [0, canonical_boundary] {
                    let tag = format!("matrix_{temp}_{fuzzy}_{boundary}");
                    with_store_engine(&tag, fuzzy, temp, boundary, |eng, _| {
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
                                let hits: Vec<_> = result
                                    .candidates
                                    .iter()
                                    .filter(|c| c.text == "杀戮尖塔")
                                    .collect();
                                let expected = fuzzy || input.starts_with('u');
                                assert_eq!(
                                    hits.len(),
                                    usize::from(expected),
                                    "{input}, temp={temp}, fuzzy={fuzzy}, boundary={boundary}, raw={raw}",
                                );
                                if let Some(hit) = hits.first() {
                                    assert_eq!(hit.consumed_length, input.len(), "{input}");
                                    assert_eq!(hit.meta.is_user_dict, !temp);
                                    assert_eq!(hit.meta.is_temp_dict, temp);
                                    let canonical = hit
                                        .meta
                                        .learn_code
                                        .as_ref()
                                        .map(|(code, _)| code.as_str())
                                        .unwrap_or(&hit.code);
                                    assert_eq!(canonical, "shalujianta", "{input}");
                                    if input.starts_with('s') {
                                        assert_eq!(
                                            hit.meta.store_code.as_deref(),
                                            Some("shalujianta"),
                                        );
                                        assert_eq!(
                                            hit.meta.learn_code,
                                            Some(("shalujianta".into(), boundary)),
                                        );
                                    }
                                }
                            }
                        }
                    });
                }
            }
        }
    }

    #[test]
    fn store_fuzzy_prefix_rejects_wrong_boundaries_and_overlong_completion() {
        for boundary in [0, 1, (1 << 0) | (1 << 3) | (1 << 5) | (1 << 9)] {
            with_store_engine(
                &format!("bounds_{boundary}"),
                true,
                false,
                boundary,
                |eng, _| {
                    let syllables = vec!["sa".into(), "lu".into(), "jian".into()];
                    let dm = eng.store_layers.as_ref().unwrap();
                    for cap in [3, 4] {
                        let hits = eng.store_prefix_with_fuzzy(
                            dm,
                            "salujiant",
                            &syllables,
                            true,
                            false,
                            30,
                            cap,
                        );
                        assert_eq!(
                            hits.iter().any(|c| c.text == "杀戮尖塔"),
                            boundary != 1 && cap == 4,
                            "boundary={boundary}, cap={cap}",
                        );
                    }
                },
            );
        }
    }

    #[test]
    fn store_prefix_is_shared_by_short_words_and_fullpinyin() {
        with_store_engine("short_fullpinyin", true, true, 0, |mut eng, store| {
            store
                .learn_temp_word("pinyin", "shenlan", "深蓝", 600, (1 << 0) | (1 << 4))
                .unwrap();
            let result = eng.convert("sfl", 30).unwrap();
            let short = result.candidates.iter().find(|c| c.text == "深蓝").unwrap();
            assert_eq!(short.consumed_length, 3);
            assert!(short.meta.is_temp_dict);
            assert_eq!(short.meta.learn_code.as_ref().unwrap().0, "shenlan");

            eng.shuangpin = None;
            let result = eng.convert("salujiant", 30).unwrap();
            let full = result
                .candidates
                .iter()
                .find(|c| c.text == "杀戮尖塔")
                .unwrap();
            assert_eq!(full.consumed_length, 9);
            assert_eq!(full.meta.learn_code, Some(("shalujianta".into(), 0)));
        });
    }

    #[test]
    fn store_prefix_uses_closed_initials_and_completion_budget() {
        with_store_engine("closed_budget", true, false, 0, |mut eng, store| {
            store
                .add_user_word("pinyin", "nianhao", "年号", 100, (1 << 0) | (1 << 4))
                .unwrap();
            store
                .learn_temp_word("pinyin", "lianhao", "连号", 1000, (1 << 0) | (1 << 4))
                .unwrap();
            store
                .learn_temp_word("pinyin", "nishan", "泥山", 1000, (1 << 0) | (1 << 2))
                .unwrap();
            eng.fuzzy_config.n_l = true;
            let dm = eng.store_layers.as_ref().unwrap();
            let syllables = vec!["nian".into()];
            let limited = eng.store_prefix_with_fuzzy(
                dm, "nianh", &syllables, true, false, 1, 2,
            );
            assert_eq!(limited.len(), 1);
            assert_eq!(limited[0].text, "年号");
            assert!(!limited[0].is_fuzzy);
            let expanded = eng.store_prefix_with_fuzzy(
                dm, "nianh", &syllables, true, false, 30, 2,
            );
            let fuzzy = expanded.iter().find(|c| c.text == "连号").unwrap();
            assert!(fuzzy.is_fuzzy);
            assert_eq!(fuzzy.meta.learn_code.as_ref().unwrap().0, "lianhao");

            let ni = vec!["ni".into()];
            let closed = eng.store_prefix_with_fuzzy(dm, "nis", &ni, true, true, 30, 2);
            assert!(!closed.iter().any(|c| c.text == "泥山"));
            let open = eng.store_prefix_with_fuzzy(dm, "nis", &ni, true, false, 30, 2);
            assert!(open.iter().any(|c| c.text == "泥山"));
        });
    }
}
