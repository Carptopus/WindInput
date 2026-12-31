use super::*;

fn word(text: &str) -> Candidate {
    Candidate {
        text: text.to_owned(),
        code: text.to_ascii_lowercase(),
        source: CandidateSource::English,
        ..Default::default()
    }
}

fn chinese() -> Vec<Candidate> {
    "甲乙丙丁戊己庚辛壬癸"
        .chars()
        .map(|ch| Candidate {
            text: ch.to_string(),
            source: CandidateSource::Pinyin,
            ..Default::default()
        })
        .collect()
}

#[test]
fn only_literal_longer_words_are_new_completions() {
    assert!(literal_word(&word("Renderer"), "rend"));
    for text in [
        "rend",
        "red",
        "render图",
        "render tool",
        "render2",
        "reprint",
    ] {
        assert!(!literal_word(&word(text), "rend"));
    }
    let mut alias = word("Other");
    alias.code = "renderer".to_owned();
    assert!(!literal_word(&alias, "rend"));
    let mut partial = word("Renderer");
    partial.is_partial = true;
    assert!(!literal_word(&partial, "rend"));
}

#[test]
fn three_keys_require_history_four_keys_allow_unseen_and_preserve_spelling() {
    let hits = vec![word("Rendering"), word("Renderer")];
    let usage = HashMap::from([("Rendering".to_owned(), 1.0)]);
    let empty = HashMap::new();
    assert!(rank(hits.clone(), 3, &HashMap::new(), &empty).is_empty());
    let known = rank(hits.clone(), 3, &usage, &empty);
    assert_eq!(known.len(), 1);
    assert_eq!(known[0].cand.text, "Rendering");
    assert_eq!(known[0].cand.code, "rendering");
    assert_eq!(known[0].cand.consumed_length, 3);
    assert!(is_completion(&known[0].cand));
    assert!(!known[0].cand.is_exact_code);
    let fresh = rank(hits.clone(), 4, &HashMap::new(), &empty);
    assert_eq!(fresh.len(), 2);
    assert_eq!(fresh[0].cand.text, "Renderer");
    let mut weighted = hits;
    weighted[0].weight = 100;
    let popular = rank(weighted, 4, &HashMap::new(), &empty);
    assert_eq!(popular[0].cand.text, "Rendering");
}

#[test]
fn same_prefix_choice_beats_more_popular_spelling_without_leaking_to_other_codes() {
    let mut common = word("Rendered");
    common.weight = 10_000;
    let hits = vec![common, word("Renderer"), word("Rendering")];
    let usage = HashMap::from([("Renderer".into(), 9.0), ("Rendering".into(), 1.0)]);
    let choice = HashMap::from([("Rendering".into(), 2)]);
    let learned = rank(hits.clone(), 4, &usage, &choice);
    assert_eq!(learned[0].cand.text, "Rendering");
    assert!(learned[0].preferred);
    let other = rank(hits.clone(), 5, &usage, &HashMap::new());
    assert_eq!(other[0].cand.text, "Renderer");
    assert!(!other[0].preferred);
    // 清空历史后，孤立偏好不应让三键补全重现，也不能抢四键首位。
    assert!(rank(hits.clone(), 3, &HashMap::new(), &choice).is_empty());
    let cleared = rank(hits, 4, &HashMap::new(), &choice);
    assert!(cleared.iter().all(|w| !w.preferred && w.votes == 0));
    assert_eq!(cleared[0].cand.text, "Rendered");
}

#[test]
fn fallback_keeps_mixed_terms_and_exposes_words_beyond_the_first_five() {
    let mixed: Vec<_> = ["测试", "展示", "设置", "配置", "速度"]
        .into_iter()
        .map(|suffix| word(&format!("Render{suffix}")))
        .collect();
    let choices = HashMap::new();
    let hits = || {
        rank(
            vec![word("Renderer"), word("Rendering")],
            4,
            &HashMap::new(),
            &choices,
        )
    };
    let mut pool = mixed.clone();
    insert(&mut pool, hits(), "rend", 7, (1, 2), 2);
    assert_eq!(pool.len(), 7);
    assert_eq!(pool.iter().filter(|c| is_completion(c)).count(), 2);
    assert_eq!(pool[6].text, "Rendering");
    let kept = pool.iter().filter(|c| !is_completion(c)).map(|c| &c.text);
    assert!(kept.eq(mixed.iter().map(|c| &c.text)));

    let mut existing = vec![word("Renderer"), word("Render测试"), word("Rendering")];
    insert(&mut existing, hits(), "rend", 7, (1, 2), 2);
    assert_eq!(existing.len(), 3);
    assert_eq!(existing[0].text, "Renderer");
    assert!(is_completion(&existing[0]));
    assert_eq!(existing[1].text, "Render测试");
    assert_eq!(existing[2].text, "Rendering");
}

#[test]
fn exact_english_chinese_and_short_pages_keep_order_and_all_words() {
    let hits = vec![word("Printed"), word("Printer"), word("Printing")];
    for size in [1, 2, 3, 5, 7, 10] {
        for n in [1, 3, 7, 10] {
            let mut pool = chinese();
            pool.truncate(n);
            pool.insert(1, word("print"));
            let base = pool.iter().map(|c| c.text.clone()).collect::<Vec<_>>();
            let words = rank(hits.clone(), 5, &HashMap::new(), &HashMap::new());
            insert(&mut pool, words, "print", size, (1, 2), 2);
            // 没有更多原候选时填满空位，不能缩短每页或丢弃后面的词。
            let pp = size.min(base.len() + 1);
            assert!(pool[..pp].iter().filter(|c| is_completion(c)).count() <= 1);
            assert_eq!(pool[0].text, "甲");
            assert_eq!(pool[1].text, "print");
            assert_eq!(pool.len(), base.len() + hits.len());
            let kept = pool.iter().filter(|c| !is_completion(c)).map(|c| &c.text);
            assert!(kept.eq(base.iter()));
            for hit in &hits {
                assert_eq!(pool.iter().filter(|c| c.text == hit.text).count(), 1);
            }
        }
    }
}

#[test]
fn global_frequency_cannot_displace_full_input_and_local_choice_can_be_reversed() {
    let usage = HashMap::from([("Printer".to_owned(), 999.0)]);
    let top = |english, other, position, phrase| {
        let choices = HashMap::from([("Printer".to_owned(), english), ("甲".to_owned(), other)]);
        let mut pool = chinese();
        pool[0].is_phrase = phrase;
        pool[0].is_exact_code = phrase;
        let words = rank(vec![word("Printer")], 4, &usage, &choices);
        insert(&mut pool, words, "prin", 7, (position, 2), 2);
        pool.iter().position(is_completion).unwrap()
    };
    assert!(top(0, 0, 1, false) > 0);
    assert_eq!(top(1, 0, 1, false), 1);
    assert_eq!(top(2, 0, 1, false), 0);
    assert_eq!(top(2, 2, 1, false), 1);
    assert!(top(2, 6, 1, false) > 1);
    assert_eq!(top(3, 0, 2, false), 1);
    assert_eq!(top(3, 0, 1, true), 1);
}

#[test]
fn known_unique_word_precedes_fragments_even_after_one_selection() {
    let mut fragments = chinese();
    for c in &mut fragments {
        c.consumed_length = 2;
    }
    // 整句也可能只消费部分按键，不保证标了 is_partial。
    fragments[0].is_sentence = true;
    let mut segment = word("pr");
    segment.consumed_length = 2;
    segment.is_partial = true;
    fragments.insert(1, segment);
    let history = HashMap::from([("Printer".to_owned(), 1.0)]);
    let position = |pool: &[Candidate], points, other, floor| {
        let choices = HashMap::from([("Printer".to_owned(), points), ("甲".to_owned(), other)]);
        let words = rank(vec![word("Printer")], 4, &history, &choices);
        let mut list = pool.to_vec();
        insert(&mut list, words, "prin", 7, (floor, 2), 2);
        let pos = list.iter().position(is_completion).unwrap();
        assert_eq!(list.remove(pos).consumed_length, 4);
        assert!(
            list.iter()
                .map(|c| &c.text)
                .eq(pool.iter().map(|c| &c.text))
        );
        pos
    };
    for votes in 0..=2 {
        assert_eq!(position(&fragments, votes, 0, 1), 0);
    }
    assert_eq!(position(&fragments, 0, 0, 2), 1);
    assert!(position(&fragments, 0, 2, 1) > 0);
    assert!(position(&fragments, 1, 1, 1) > 0);
    for consumed in [0, 4] {
        let mut pool = fragments.clone();
        pool[0].consumed_length = consumed;
        assert_eq!(position(&pool, 0, 0, 1), 1);
    }
    for protected in [word("prin"), word("Print设置")] {
        let mut pool = fragments.clone();
        pool.insert(0, protected);
        assert_eq!(position(&pool, 0, 0, 1), 1);
    }
    let mut with_full = fragments.clone();
    with_full[1].consumed_length = 4;
    with_full[1].is_partial = false;
    assert_eq!(position(&with_full, 0, 0, 1), 2);
    fragments[0].is_phrase = true;
    assert_eq!(position(&fragments, 0, 0, 1), 1);
}

#[test]
fn only_fragments_allow_several_unseen_words_but_three_keys_stay_restricted() {
    let check = |input: &str, hits, history: &HashMap<String, f64>| {
        let mut list = chinese();
        for c in &mut list {
            c.consumed_length = 2;
            c.is_partial = true;
        }
        let words = rank(hits, input.len(), history, &HashMap::new());
        insert(&mut list, words, input, 7, (1, 2), 2);
        list.iter().take_while(|c| is_completion(c)).count()
    };
    let cold = HashMap::new();
    assert_eq!(check("prin", vec![word("Printer")], &cold), 1);
    let hits = vec![word("Printer"), word("Printed")];
    assert_eq!(check("prin", hits.clone(), &cold), 2);
    let history = HashMap::from([("Printer".to_owned(), 3.0)]);
    assert_eq!(check("pri", hits.clone(), &history), 0);
    assert_eq!(check("prin", hits, &history), 2);
}

#[test]
fn page_shares_follow_consumed_keys_and_preserve_whole_words_and_fragments() {
    let hits: Vec<_> = (b'a'..=b'n')
        .map(|ch| word(&format!("print{}", ch as char)))
        .collect();
    for (used, expected) in [(1, 6), (2, 5), (3, 4), (4, 3), (5, 1), (0, 1)] {
        let mut pool = chinese();
        for c in &mut pool {
            c.consumed_length = used;
        }
        pool.insert(0, word("print"));
        let words = rank(hits.clone(), 5, &HashMap::new(), &HashMap::new());
        insert(&mut pool, words, "print", 7, (1, 2), 2);
        assert_eq!(pool[0].text, "print");
        assert_eq!(pool.iter().position(|c| c.text == "甲"), Some(expected));
        let out = pool.iter().filter(|c| is_completion(c)).map(|c| &c.text);
        assert!(out.eq(hits.iter().map(|c| &c.text)));
        let base = pool.iter().skip(1).filter(|c| !is_completion(c));
        assert!(base.map(|c| &c.text).eq(chinese().iter().map(|c| &c.text)));
    }
}

#[test]
fn choosing_the_exact_word_keeps_alternatives_and_only_the_winner_can_pass_it() {
    for (chosen, head) in [("print", "print"), ("Printing", "Printing")] {
        let mut pool = chinese();
        for c in &mut pool {
            c.consumed_length = 2;
        }
        pool.insert(0, word("print"));
        let hits = vec![word("Printer"), word("Printing"), word("Printed")];
        let history = HashMap::from([(chosen.to_owned(), 1.0)]);
        let choices = HashMap::from([(chosen.to_owned(), 2)]);
        let words = rank(hits, 5, &history, &choices);
        insert(&mut pool, words, "print", 7, (1, 2), 2);
        assert_eq!(pool[0].text, head);
        assert_eq!(pool.iter().position(|c| c.text == "甲"), Some(4));
        let original = pool.iter().position(|c| c.text == "print");
        assert_eq!(original, Some(usize::from(head != "print")));
    }
}

#[test]
fn spelling_boundary_surfaces_unranked_names_without_overriding_history() {
    let mut common = word("Readers");
    common.weight = 600;
    let hits = vec![common, word("ReadList"), word("ReadLater")];
    let cold = rank(hits.clone(), 4, &HashMap::new(), &HashMap::new());
    assert_eq!(cold[0].cand.text, "ReadList");
    let ordinary = vec![hits[0].clone(), word("Readings")];
    let ordinary = rank(ordinary, 4, &HashMap::new(), &HashMap::new());
    assert_eq!(ordinary[0].cand.text, "Readers");
    let usage = HashMap::from([("Readers".to_owned(), 1.0)]);
    let learned = rank(hits, 4, &usage, &HashMap::new());
    assert_eq!(learned[0].cand.text, "Readers");
}

#[test]
fn completing_more_letters_or_narrowing_the_pool_improves_the_default_slot() {
    let position = |prefix: &str, options: &[&str]| {
        let mut pool = chinese();
        let words = rank(
            options.iter().map(|text| word(text)).collect(),
            prefix.len(),
            &HashMap::new(),
            &HashMap::new(),
        );
        insert(&mut pool, words, prefix, 7, (1, 2), 2);
        pool.iter().position(is_completion).unwrap()
    };
    let ambiguous = position("prin", &["Printed", "Printer", "Printing", "Printout"]);
    let unique = position("prin", &["Printer"]);
    let last = position("printe", &["Printer"]);
    assert!(ambiguous > unique && unique > last && last > 0);
}

#[test]
fn reliable_chinese_leads_and_full_english_quota_defers_to_next_page() {
    let mut pool = chinese();
    for c in &mut pool[..4] {
        c.is_common = true;
        c.meta.is_user_dict = true;
    }
    let fresh = || rank(vec![word("Printed")], 5, &HashMap::new(), &HashMap::new());
    insert(&mut pool, fresh(), "print", 7, (1, 2), 2);
    assert_eq!(pool.iter().position(is_completion), Some(4));
    let mut exact = chinese();
    exact.insert(1, word("print"));
    insert(&mut exact, fresh(), "print", 7, (1, 2), 1);
    assert_eq!(exact.iter().position(is_completion), Some(7));
}
