fn dict_cand(text: &str) -> Candidate {
    Candidate {
        text: text.to_string(),
        source: CandidateSource::English,
        ..Default::default()
    }
}

fn phrase_cand(text: &str) -> Candidate {
    Candidate {
        text: text.to_string(),
        source: CandidateSource::Phrase,
        is_phrase: true,
        is_exact_code: true,
        ..Default::default()
    }
}

/// `InDict` 只认英文词库来源：文本相同但来源是短语的那条不得让判据成立。
///
/// 默认英文方案不加载短语（`[phrases] enabled = false`），端到端测不出，只能直接喂判据
/// 含短语的表；定制层或第三方方案打开 `[phrases]` 后才会走到。
#[test]
fn in_dict_ignores_non_dictionary_sources() {
    let raw = "zzq";
    assert!(
        !wants_raw_candidate(
            RawCandidateMode::InDict,
            raw,
            &[phrase_cand("zzq")],
            None,
            false
        ),
        "短语文本恰好等于所打原文，不代表这个词在英文词库里"
    );
    assert!(
        wants_raw_candidate(
            RawCandidateMode::InDict,
            raw,
            &[dict_cand("zzq")],
            None,
            false
        ),
        "同样的文本、来源是英文词库时，判据必须成立"
    );
    // 混表：短语在前、词库在后，仍应以词库那条为准。
    assert!(
        wants_raw_candidate(
            RawCandidateMode::InDict,
            raw,
            &[phrase_cand("zzq"), dict_cand("zzq")],
            None,
            false
        ),
        "混表下只要存在词库同名候选，判据就该成立"
    );
}

/// 另外两档不看 `dict`，恒定返回。
#[test]
fn always_and_off_ignore_the_dictionary() {
    assert!(wants_raw_candidate(
        RawCandidateMode::Always,
        "zzq",
        &[],
        None,
        false
    ));
    assert!(!wants_raw_candidate(
        RawCandidateMode::Off,
        "zzq",
        &[dict_cand("zzq")],
        None,
        false
    ));
}

/// 被屏蔽的词仍算词库词：`InDict` 下原文条不因屏蔽消失。按它本来会显示的样子比：字面，或大小写
/// 跟随开着时投影后的形态；`OK` 不因屏蔽了 `ok` 而算。
#[test]
fn in_dict_counts_blocked_word() {
    let blocked: std::collections::HashSet<String> = ["help".to_string()].into();
    let in_dict = |raw: &str, follow: bool| {
        wants_raw_candidate(RawCandidateMode::InDict, raw, &[], Some(&blocked), follow)
    };
    assert!(in_dict("help", false));
    assert!(in_dict("Help", true), "投影后 help → Help");
    assert!(!in_dict("Help", false), "不跟随大小写时 help 不显示成 Help");
    assert!(!in_dict("Hel", true), "前缀不算");
    assert!(!wants_raw_candidate(
        RawCandidateMode::InDict,
        "help",
        &[],
        None,
        false
    ));
}

use super::*;

fn texts(v: &[Candidate]) -> Vec<&str> {
    v.iter().map(|c| c.text.as_str()).collect()
}

/// 四种开关组合的产出，逐格钉住。
#[test]
fn switch_matrix() {
    assert_eq!(
        texts(&english_head_candidates("Hel", true, true)),
        vec!["Hel", "hel", "HEL"],
        "原文在最前，变形跟随（首字母大写形态等于原文，已被剔除）"
    );
    assert_eq!(
        texts(&english_head_candidates("Hel", true, false)),
        vec!["Hel"]
    );
    assert_eq!(
        texts(&english_head_candidates("Hel", false, true)),
        vec!["hel", "HEL"],
        "不要原文时只剩变形"
    );
    assert!(
        english_head_candidates("Hel", false, false).is_empty(),
        "两者皆关 = 无头部候选，调用方走既有路径"
    );
}

/// 空输入恒空——别让它产出一条空文本候选（那会在候选窗里显示成一个空行）。
#[test]
fn empty_input_yields_nothing() {
    assert!(english_head_candidates("", true, true).is_empty());
}

/// 头部候选不带 `source` / `code`：写端据此把它们排除在词频之外。
///
/// 带上 source 会往词频表里静默写一批读端永远查不中的孤儿键。
#[test]
fn head_candidates_carry_no_source_or_code() {
    for c in english_head_candidates("Hel", true, true) {
        assert_eq!(c.source, wind_candidate::CandidateSource::default());
        assert!(c.code.is_empty(), "头部候选不得带码：{}", c.text);
    }
}

// ── 大小写投影 ─────────────────────────────────────────────────────

/// 用户给的两个例子，逐格钉住。
#[test]
fn projects_user_examples() {
    assert_eq!(project_to_input_case("Hi", "hill").as_deref(), Some("Hill"));
    assert_eq!(project_to_input_case("WoW", "wow").as_deref(), Some("WoW"));
    assert_eq!(
        project_to_input_case("WoW", "wowed").as_deref(),
        Some("WoWed"),
        "超出输入长度的后缀保留词库原文"
    );
}

/// 全小写输入不投影——绝大多数击键走这条零分配快路。
#[test]
fn all_lowercase_input_projects_nothing() {
    assert_eq!(project_to_input_case("hi", "hill"), None);
    assert_eq!(project_to_input_case("", "hill"), None);
}

/// 单向：小写位不把词库自带的大写压下去，否则 `China` / `iPhone` 再也打不出来。
#[test]
fn lowercase_never_overwrites_dict_case() {
    assert_eq!(
        project_to_input_case("chi", "China"),
        None,
        "无大写输入 ⇒ 不投影"
    );
    assert_eq!(
        project_to_input_case("Iph", "iPhone").as_deref(),
        Some("IPhone"),
        "用户按了 Shift 才覆盖，且只覆盖他按了的那两位"
    );
}

/// 字母不对应 ⇒ 整条放弃，不产出杂合体。
#[test]
fn mismatched_letters_abandon_whole_candidate() {
    assert_eq!(project_to_input_case("Wo", "xyz"), None);
    assert_eq!(
        project_to_input_case("Wo", "w-o"),
        None,
        "非字母位同样按不对应处理（短语/命令类候选原样留下）"
    );
}

/// 投影结果与原文相同时返回 `None`，避免调用方白记一次 `case_source`。
#[test]
fn no_change_yields_none() {
    assert_eq!(
        project_to_input_case("Hi", "Hill"),
        None,
        "词库本就是这个形态"
    );
}

/// 三档循环闭合。
#[test]
fn variant_cycles_back_to_default() {
    let mut v = CaseVariant::Default;
    v = v.next();
    assert_eq!(v, CaseVariant::Upper);
    v = v.next();
    assert_eq!(v, CaseVariant::Lower);
    assert_eq!(v.next(), CaseVariant::Default);
}

/// 记账文本恒是投影前的词库原文——两端不同源就是英文词频静默失效。
#[test]
fn projection_keeps_original_text_for_freq() {
    let mut cands = vec![Candidate {
        text: "hill".into(),
        ..Default::default()
    }];
    apply_english_case(&mut cands, "Hi", CaseVariant::Default);
    assert_eq!(cands[0].text, "Hill", "显示与上屏用投影后");
    assert_eq!(cands[0].freq_text(), "hill", "记账用投影前");
}

/// 档位切换连续改写同一条候选时，`case_source` 仍是词库原文而非上一档的形态。
#[test]
fn variant_switch_keeps_original_not_previous_form() {
    let mut cands = vec![Candidate {
        text: "hill".into(),
        ..Default::default()
    }];
    apply_english_case(&mut cands, "Hi", CaseVariant::Default);
    apply_english_case(&mut cands, "Hi", CaseVariant::Upper);
    assert_eq!(cands[0].text, "HILL");
    assert_eq!(cands[0].freq_text(), "hill");
}

/// 全大写/全小写档整条套形，与输入形态无关。
#[test]
fn upper_and_lower_variants_ignore_input_shape() {
    let mk = || {
        vec![Candidate {
            text: "hill".into(),
            ..Default::default()
        }]
    };
    let mut up = mk();
    apply_english_case(&mut up, "hi", CaseVariant::Upper);
    assert_eq!(up[0].text, "HILL", "输入全小写也照样全大写");
    let mut low = mk();
    low[0].text = "China".into();
    apply_english_case(&mut low, "Chi", CaseVariant::Lower);
    assert_eq!(low[0].text, "china");
}

/// 去重保序保留首条。
#[test]
fn dedup_keeps_first_occurrence() {
    let mut v: Vec<Candidate> = ["Hi", "hi", "Hi", "HI"]
        .iter()
        .map(|t| Candidate {
            text: (*t).into(),
            ..Default::default()
        })
        .collect();
    dedup_by_text(&mut v);
    assert_eq!(texts(&v), vec!["Hi", "hi", "HI"]);
}

/// 头部格由同名英文词库候选占据；同名短语不算（照旧被头部吃掉），其余词库段保序。
#[test]
fn merge_head_keeps_dict_word_in_head_slot() {
    let mut word = dict_cand("hello");
    word.code = "hello".into();
    word.comment = "释义".into();
    let head = english_head_candidates("hello", true, true);
    let dict = vec![
        dict_cand("help"),
        phrase_cand("HELLO"),
        word,
        dict_cand("Hello"),
    ];
    let merged = merge_head_with_dict(head, dict);
    assert_eq!(texts(&merged), vec!["hello", "Hello", "HELLO", "help"]);
    assert_eq!(
        merged[0].source,
        CandidateSource::English,
        "原文那一格是词库词"
    );
    assert_eq!(merged[0].comment, "释义", "词库词的属性保留");
    assert_eq!(merged[1].source, CandidateSource::English, "变形格同理");
    assert_eq!(
        merged[2].source,
        CandidateSource::None,
        "同名短语不占格：头部变形照旧，短语被吃掉"
    );
}

/// 词库同时有 `asp`（词频更高）与 `ASP`，输入 `ASP`：投影后的 `asp` 与真 `ASP` 同名。
/// 占据头部格的必须是没被改写的真 `ASP`，投影出来的那条被吃掉。
#[test]
fn merge_head_prefers_unrewritten_dict_word() {
    let mut dict = vec![dict_cand("asp"), dict_cand("ASP")];
    assert!(apply_english_case(&mut dict, "ASP", CaseVariant::Default));
    assert_eq!(
        texts(&dict),
        vec!["ASP", "ASP"],
        "前提：asp 投影后与真 ASP 同名"
    );
    let merged = merge_head_with_dict(english_head_candidates("ASP", true, false), dict);
    assert_eq!(texts(&merged), vec!["ASP"]);
    assert_eq!(merged[0].source, CandidateSource::English);
    assert_eq!(
        merged[0].case_source, None,
        "头部格是真 ASP，不是投影出来的 asp"
    );
}

/// 改写后同名时保留未被改写的那条，且占首次出现的那一格（位次不变）。
#[test]
fn dedup_prefers_unrewritten_and_keeps_slot() {
    let mut v = vec![dict_cand("asp"), dict_cand("help"), dict_cand("ASP")];
    for (i, c) in v.iter_mut().enumerate() {
        c.natural_order = i as i32;
    }
    assert!(apply_english_case(&mut v, "ASP", CaseVariant::Default));
    dedup_by_text(&mut v);
    assert_eq!(texts(&v), vec!["ASP", "help"]);
    assert_eq!(v[0].case_source, None, "留下的是真 ASP");
    assert_eq!(v[0].natural_order, 0, "占首次出现那一格的位次");
    // 都改写过 / 都没改写：仍保留首条。
    let mut w = vec![dict_cand("hill"), dict_cand("HILL")];
    w[1].case_source = Some("Hill".into());
    w[0].case_source = Some("hill".into());
    w[0].text = "HILL".into();
    dedup_by_text(&mut w);
    assert_eq!(w[0].freq_text(), "hill");
}

/// 无字母的输入三形态相同，变形为空——只剩原文。
#[test]
fn non_alpha_input_has_no_variants() {
    assert_eq!(
        texts(&english_head_candidates("123", true, true)),
        vec!["123"]
    );
}

fn collision_chinese(text: &str, code: &str) -> Candidate {
    Candidate {
        text: text.into(),
        code: code.into(),
        source: CandidateSource::Pinyin,
        is_common: true,
        ..Default::default()
    }
}

#[test]
fn pinyin_enter_checks_ambiguity_without_treating_partial_matches_as_words() {
    use crate::english_learn::needs_confirmation;

    assert!(needs_confirmation("qzv", false, &[]));
    assert!(needs_confirmation("nihao", false, &[]));
    assert!(needs_confirmation("nihc", true, &[]));
    let code = "qzxvjkpt";
    assert!(!needs_confirmation(code, false, &[]));
    let mut c = collision_chinese("示例", code);
    c.consumed_length = code.len();
    assert!(needs_confirmation(code, false, &[c.clone()]));
    c.is_synthesized = true;
    assert!(!needs_confirmation(code, false, &[c.clone()]));
    c.is_synthesized = false;
    c.consumed_length = 2;
    assert!(!needs_confirmation(code, false, &[c.clone()]));
    c.is_direct_aux = true;
    assert!(needs_confirmation(code, false, &[c]));
}

#[test]
fn only_a_complete_projected_spelling_confirms_the_case() {
    use crate::english_learn::projected_spelling;

    let mut c = collision_english("Qzxvjkpt");
    c.case_source = Some("qzxvjkpt".into());
    c.is_exact_code = false;
    assert!(!projected_spelling(&c));
    c.is_exact_code = true;
    assert!(projected_spelling(&c));
    c.case_source = None;
    assert!(!projected_spelling(&c));
}

fn collision_english(text: &str) -> Candidate {
    Candidate {
        code: text.to_ascii_lowercase(),
        ..dict_cand(text)
    }
}

#[test]
fn mixed_whole_competes_with_chinese_without_promoting_segments_or_overriding_pins() {
    let mut mixed = dict_cand("维生素C");
    mixed.code = "wwugsuc".into();
    mixed.is_fuzzy = true;
    mixed.consumed_length = 7;
    let chinese = collision_chinese("维生素从", "weishengsucong");
    let learned = std::collections::HashMap::from([(
        mixed.text.clone(),
        wind_store::freq::FreqRecord {
            count: 8,
            last_used: 1_000_000,
        },
    )]);
    let rank = |list: &mut [Candidate], floor, records: &std::collections::HashMap<_, _>| {
        wind_engine::freq_rerank::rerank_composed(
            list,
            records,
            &Default::default(),
            1_000_000,
            wind_store::freq::FreqProfile::default(),
            wind_engine::manager::PromotePrefix::Single,
            "wwugsuc",
            floor,
        );
    };
    let mut list = vec![chinese.clone(), mixed.clone()];
    rank(&mut list, 0, &Default::default());
    assert_eq!(list[0].text, chinese.text);
    rank(&mut list, 1, &learned);
    assert_eq!(list[0].text, chinese.text);
    rank(&mut list, 0, &learned);
    assert_eq!(list[0].text, mixed.text);
    assert_eq!(list[0].code, "wwugsuc");
    let mut protected = vec![phrase_cand("快捷短语"), mixed.clone()];
    rank(&mut protected, 0, &learned);
    assert_eq!(protected[0].text, "快捷短语");
    mixed.is_partial = true;
    mixed.consumed_length = 5;
    let mut partial = vec![chinese, mixed];
    rank(&mut partial, 0, &learned);
    assert_eq!(partial[0].text, "维生素从");
}

fn collision_rerank(
    cands: &mut [Candidate],
    code: &str,
    floor: usize,
    counts: &[(&str, u32, i64)],
) {
    let recs = counts
        .iter()
        .map(|(text, count, last_used)| {
            (
                text.to_string(),
                wind_store::freq::FreqRecord {
                    count: *count,
                    last_used: *last_used,
                },
            )
        })
        .collect();
    wind_engine::freq_rerank::rerank_composed(
        cands,
        &recs,
        &Default::default(),
        1_000_000,
        wind_store::freq::FreqProfile::default(),
        wind_engine::manager::PromotePrefix::Single,
        code,
        floor,
    );
}

#[test]
fn explicit_english_choices_promote_without_changing_case_or_chinese_order() {
    for word in ["AI", "ID", "zip"] {
        let code = word.to_ascii_lowercase();
        let base = vec![
            collision_chinese("甲", &code),
            collision_chinese("乙", &code),
            collision_chinese("丙", &code),
            collision_chinese("丁", &code),
            collision_english(word),
        ];
        let mut fresh = base.clone();
        collision_rerank(&mut fresh, &code, 0, &[]);
        assert_eq!(
            fresh.iter().map(|c| &c.text).collect::<Vec<_>>(),
            base.iter().map(|c| &c.text).collect::<Vec<_>>()
        );
        let mut once = base.clone();
        collision_rerank(&mut once, &code, 0, &[(word, 1, 1_000_000)]);
        let once_pos = once.iter().position(|c| c.text == word).unwrap();
        assert_eq!(
            once_pos, 2,
            "一次选择只兑现一次位置提升，不能在本轮递归前移"
        );
        let mut repeated = base;
        collision_rerank(&mut repeated, &code, 0, &[(word, 8, 1_000_000)]);
        assert!(repeated.iter().position(|c| c.text == word).unwrap() < once_pos);
        assert_eq!(
            repeated
                .iter()
                .filter(|c| c.source == CandidateSource::Pinyin)
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>(),
            ["甲", "乙", "丙", "丁"]
        );
        assert_eq!(repeated[0].text, word);
    }
}

#[test]
fn english_collision_preserves_phrase_boundaries_position_floor_and_prefixes() {
    let mut cands = vec![
        phrase_cand("固定短语"),
        collision_chinese("甲", "ai"),
        collision_chinese("乙", "ai"),
        collision_english("AI"),
    ];
    collision_rerank(&mut cands, "ai", 0, &[("AI", 100, 1_000_000)]);
    assert_eq!(cands[0].text, "固定短语");
    assert_eq!(cands[1].text, "AI");
    let mut floored = vec![
        collision_chinese("甲", "ai"),
        collision_chinese("乙", "ai"),
        collision_english("AI"),
    ];
    collision_rerank(&mut floored, "ai", 1, &[("AI", 100, 1_000_000)]);
    assert_eq!(floored[0].text, "甲");
    assert_eq!(floored[1].text, "AI");
    let mut prefix = vec![collision_chinese("甲", "ai"), collision_english("Air")];
    collision_rerank(&mut prefix, "ai", 0, &[("Air", 100, 1_000_000)]);
    assert_eq!(prefix[0].text, "甲");
    let mut case = vec![collision_chinese("甲", "ai"), collision_english("AI")];
    collision_rerank(&mut case, "ai", 0, &[("ai", 100, 1_000_000)]);
    assert_eq!(case[0].text, "甲", "不同写法的历史不混入");
}

#[test]
fn learned_exact_english_competes_with_direct_aux_only_after_selection() {
    let mut aux = collision_chinese("甲", "jia");
    aux.is_direct_aux = true;
    aux.consumed_length = 3;
    let mut items = vec![aux, collision_english("zip")];
    collision_rerank(&mut items, "zip", 0, &[]);
    assert_eq!(items[0].text, "甲");
    collision_rerank(&mut items, "zip", 0, &[("zip", 8, 1_000_000)]);
    assert_eq!(items[0].text, "zip");
    assert!(items[1].is_direct_aux);
}

#[test]
fn english_collision_competes_with_recent_chinese_and_loses_stale_preference() {
    let base = vec![
        collision_chinese("甲", "ai"),
        collision_chinese("乙", "ai"),
        collision_english("AI"),
    ];
    let mut recent = base.clone();
    collision_rerank(
        &mut recent,
        "ai",
        0,
        &[("甲", 20, 1_000_000), ("AI", 2, 1_000_000)],
    );
    assert_eq!(recent[0].text, "甲", "高频中文仍参与竞争");
    let mut stale = base;
    collision_rerank(
        &mut stale,
        "ai",
        0,
        &[("AI", 20, -10_000_000), ("甲", 3, 1_000_000)],
    );
    assert_eq!(stale[0].text, "甲", "旧记录衰减后不压过近期常用中文");
    assert_eq!(stale[1].text, "AI", "保留长期使用证据");
}
#[test]
fn selected_english_frequency_is_reused_from_store_after_reopening_coordinator() {
    use crate::coordinator::Coordinator;
    use std::sync::Arc;
    use wind_config::Config;
    use wind_store::Store;

    let root = std::env::temp_dir().join(format!(
        "wind_english_collision_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    ));
    std::fs::create_dir_all(root.join("schemas")).unwrap();
    std::fs::write(
        root.join("schemas/mini.dict.yaml"),
        "---\nname: mini\nversion: \"1\"\nsort: by_weight\n...\n甲\tjia\t3000\n乙\tyi\t2000\n",
    )
    .unwrap();
    std::fs::write(
        root.join("schemas/py_collision.schema.toml"),
        "[schema]\nid = \"py_collision\"\n[engine]\ntype = \"pinyin\"\n\
         [[dictionaries]]\nid = \"mini\"\npath = \"mini.dict.yaml\"\n\
         type = \"rime_pinyin\"\ndefault = true\n",
    )
    .unwrap();
    let mut cfg = Config::default();
    cfg.schema.active = "py_collision".into();
    cfg.schema.available = vec!["py_collision".into()];
    cfg.schema.pinyin.frequency.enabled = true;
    // 英文桶关闭仍可用主拼音桶；这也是默认配置下的真实选词路径。
    cfg.schema.english.frequency.enabled = false;
    let store = Arc::new(Store::open(&root.join("user.redb")).unwrap());
    {
        let coord = Coordinator::new_headless_with_store(cfg.clone(), Some(&root), store.clone());
        assert_eq!(
            coord.engine_mgr.current_engine_type(),
            Some(wind_engine::EngineType::Pinyin)
        );
        for word in ["AI", "ID", "zip"] {
            let cand = collision_english(word);
            for _ in 0..8 {
                coord.record_selection_cand(&cand.code, &cand);
            }
            assert_eq!(
                store
                    .get_freq("pinyin", &cand.code, word)
                    .unwrap()
                    .unwrap()
                    .count,
                8
            );
            assert!(
                store
                    .get_freq("english", &cand.code, word)
                    .unwrap()
                    .is_none()
            );
            if word != word.to_ascii_lowercase() {
                assert!(
                    store
                        .get_freq("pinyin", &cand.code, &word.to_ascii_lowercase())
                        .unwrap()
                        .is_none()
                );
            }
        }
    }
    // 只在首次打开的可写实例准备历史。
    for _ in 0..12 {
        store.record_freq("english", "sdk", "SDK").unwrap();
    }
    // 两边各一条同一选择，合并时取最大值。若相加为两次，第 2 位会超过第 1 位。
    for schema in ["pinyin", "english"] {
        store.record_freq(schema, "ide", "IDE").unwrap();
    }
    store.record_freq("pinyin", "api", "API").unwrap();
    for _ in 0..2 {
        store.record_freq("english", "api", "API").unwrap();
    }
    // 协调器的共享引擎可能继续持有原 Store。显式落盘后用新实例只读验证，
    // 不要求原实例的所有共享引用都已销毁。
    store.flush_user_data().unwrap();
    drop(store);
    let store = Arc::new(Store::open(&root.join("user.redb")).unwrap());
    let coord = Coordinator::new_headless_with_store(cfg.clone(), Some(&root), store.clone());
    assert_eq!(
        coord.engine_mgr.current_engine_type(),
        Some(wind_engine::EngineType::Pinyin)
    );
    for word in ["AI", "ID", "zip"] {
        let code = word.to_ascii_lowercase();
        assert_eq!(
            store
                .get_freq("pinyin", &code, word)
                .unwrap()
                .unwrap()
                .count,
            8
        );
        let mut cands = vec![
            collision_chinese("甲", &code),
            collision_chinese("乙", &code),
            collision_english(word),
        ];
        coord.rank_composed_candidates(&mut cands, &code, 1);
        assert_eq!(cands[0].text, word);
    }
    // 模拟仅有英文方案历史的旧用户。拼音下按原文读取，单纯查询不回填另一份计数。
    let ranked = |word: &str| {
        let code = word.to_ascii_lowercase();
        let mut list = vec![
            collision_chinese("甲", &code),
            collision_english(word),
        ];
        coord.rank_composed_candidates(&mut list, &code, 1);
        list[0].text.clone()
    };
    assert_eq!(ranked("SDK"), "SDK");
    assert_eq!(ranked("sdk"), "甲");
    assert!(store.get_freq("pinyin", "sdk", "SDK").unwrap().is_none());
    assert_eq!(store.get_freq("english", "sdk", "SDK").unwrap().unwrap().count, 12);

    assert_eq!(ranked("IDE"), "甲");
    assert_eq!(ranked("API"), "API");

    cfg.schema.pinyin.frequency.enabled = false;
    let disabled = Coordinator::new_headless_with_store(cfg, Some(&root), store);
    let mut cands = vec![collision_chinese("甲", "ai"), collision_english("AI")];
    disabled.rank_composed_candidates(&mut cands, "ai", 1);
    assert_eq!(cands[0].text, "甲", "关闭调频后不读取已有偏好");
}
