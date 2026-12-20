use dictate_linux::text_cleanup::remove_fillers;
use dictate_linux::vocabulary::{VocabEntry, Vocabulary};

fn check(input: &str, expected: &str) {
    assert_eq!(remove_fillers(input), expected, "input: {input:?}");
}

#[test]
fn drops_fillers_and_their_commas() {
    check(
        "Um, so I think, uh, we should ship it.",
        "So I think, we should ship it.",
    );
    check(
        "Yes, let's do that. Um PostHog yep.",
        "Yes, let's do that. PostHog yep.",
    );
    check("Uh I'm currently testing it", "I'm currently testing it");
    check(
        "We could collapse um like the week and uh",
        "We could collapse like the week and",
    );
    check("Erm... well, hmm, okay!", "Well, okay!");
    check("er… ah, let's ship it?", "Let's ship it?");
}

#[test]
fn leaves_real_words_and_filenames_alone() {
    check(
        "The umbrella is under the user's desk.",
        "The umbrella is under the user's desk.",
    );
    check("Check the hmm-style log", "Check the hmm-style log");
    check(
        "Open server.ts and agent.md",
        "Open server.ts and agent.md",
    );
    check("Ahead of the error", "Ahead of the error");
    check("summer error hammer", "Summer error hammer");
}

#[test]
fn capitalises_where_a_filler_started_the_sentence() {
    check("Done. Um, next one.", "Done. Next one.");
    check("Wait! Uh, really? Erm, yes.", "Wait! Really? Yes.");
}

#[test]
fn mends_double_commas_and_dangling_punctuation() {
    check("Well, um, , actually, uh.", "Well, actually.");
    check("Um, , hello world", "Hello world");
    check("   ", "");
    check("um, uh, hmm", "");
    check("um, uh.", "");
    check("erm... ?", "");
}

#[test]
fn vocabulary_aliases_swap_whole_words_case_insensitively() {
    let v = Vocabulary::new(vec![
        VocabEntry {
            term: "tmux".into(),
            aliases: vec!["tumux".into(), "t mux".into()],
        },
        VocabEntry {
            term: "PostHog".into(),
            aliases: vec!["post hog".into()],
        },
    ]);
    assert_eq!(
        v.apply_aliases("Run Tumux and check Post Hog"),
        "Run tmux and check PostHog"
    );
    assert_eq!(
        v.apply_aliases("a tumuxed word and lamppost hogs"),
        "a tumuxed word and lamppost hogs"
    );
    assert_eq!(v.apply_aliases("use T MUX now."), "use tmux now.");
}

#[test]
fn vocabulary_longest_alias_wins() {
    let v = Vocabulary::new(vec![
        VocabEntry {
            term: "Short".into(),
            aliases: vec!["post".into()],
        },
        VocabEntry {
            term: "PostHog Cloud".into(),
            aliases: vec!["post hog cloud".into()],
        },
        VocabEntry {
            term: "PostHog".into(),
            aliases: vec!["post hog".into()],
        },
    ]);
    assert_eq!(
        v.apply_aliases("open post hog cloud and post hog"),
        "open PostHog Cloud and PostHog"
    );
}

#[test]
fn vocabulary_parse_ignores_comments_and_blank_lines() {
    let raw = r#"
        # Header comment

        Claude Code: clawed code, cloud code
          # Indented comment
        tmux: tumux, t mux, ,
        Hono
    "#;
    let v = Vocabulary::parse(raw);
    assert_eq!(v.entries.len(), 3);
    assert_eq!(v.entries[0].term, "Claude Code");
    assert_eq!(v.entries[0].aliases, vec!["clawed code", "cloud code"]);
    assert_eq!(v.entries[1].term, "tmux");
    assert_eq!(v.entries[1].aliases, vec!["tumux", "t mux"]);
    assert_eq!(v.entries[2].term, "Hono");
    assert!(v.entries[2].aliases.is_empty());
}
