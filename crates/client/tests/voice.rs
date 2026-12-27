//! The voice's queue, subjects, policies, interruption and log rules, with
//! a recording speech backend and the test clock. Speech lasts 0.1 s per
//! character (the default `wait_delay_per_character`).

use soundrts::clock::Clock;
use soundrts::input::{Key, Mods};
use soundrts::message::{Category, Count, News, Policy, Rank, Subject};
use soundrts::testkit::{Harness, Script, SpeechEvent};
use soundrts::tts::{Progress, SpeechEnd};
use soundrts::voice::{Heard, LOG_LIMIT, Voice};
use soundrts_world::msg::{Msg, MsgPart};
use soundrts_world::{Place, SquareId};

fn t(s: &str) -> Msg {
    vec![MsgPart::literal(s)]
}

/// News of `category` that is spoken.
fn tell(v: &mut Voice, category: Category, s: &str) {
    v.news(News::new(category, t(s)), Policy::Speak);
}

fn info(v: &mut Voice, s: &str) {
    tell(v, Category::Production, s);
}

fn chat(v: &mut Voice, s: &str) {
    tell(v, Category::Chat, s);
}

/// Lets the voice run for `seconds`, updating it every 0.1 s.
fn run(h: &mut Harness, seconds: f64) {
    for _ in 0..(seconds * 10.0).round() as usize {
        h.clock.advance(0.1);
        h.client.voice.update();
    }
}

/// The log, as each message's texts and whether it was heard.
fn log(h: &Harness) -> Vec<(String, Heard)> {
    h.client
        .voice
        .log()
        .map(|e| {
            let texts: Vec<String> = e.parts().iter().map(MsgPart::to_string).collect();
            (texts.join(" "), e.heard())
        })
        .collect()
}

#[test]
fn a_null_character_does_not_silence_the_words_around_it() {
    let mut h = Harness::new("en", Script::new());
    h.client.voice.alert(&t("The Isle\0of Skye"));
    assert_eq!(h.spoken(), ["The Isle of Skye"]);
    assert_eq!(h.client.voice.copy().as_deref(), Some("The Isle of Skye"));
}

#[test]
fn newer_news_about_a_subject_replaces_the_unheard_news_about_it_and_not_another() {
    let mut h = Harness::new("en", Script::new());
    let v = &mut h.client.voice;
    info(v, "aaaaaaaaaa");
    let gold = |s: &str| News::new(Category::Economy, t(s)).about(Subject::Resource(0));
    let wood = |s: &str| News::new(Category::Economy, t(s)).about(Subject::Resource(1));
    v.news(gold("10 gold"), Policy::Speak);
    v.news(wood("10 wood"), Policy::Speak);
    v.news(gold("20 gold"), Policy::Speak);
    run(&mut h, 6.0);
    // The newer count takes the older one's turn.
    assert_eq!(h.spoken(), ["aaaaaaaaaa", "20 gold", "10 wood"]);
    // The count replaced is not kept: the newer one says it all.
    let texts: Vec<String> = log(&h).into_iter().map(|(s, _)| s).collect();
    assert_eq!(texts, ["aaaaaaaaaa", "20 gold", "10 wood"]);
}

#[test]
fn news_about_a_subject_being_said_does_not_replace_it() {
    let mut h = Harness::new("en", Script::new());
    let gold = |s: &str| News::new(Category::Economy, t(s)).about(Subject::Resource(0));
    h.client.voice.news(gold("10 gold"), Policy::Speak);
    run(&mut h, 0.3);
    h.client.voice.news(gold("20 gold"), Policy::Speak);
    run(&mut h, 3.0);
    assert_eq!(h.spoken(), ["10 gold", "20 gold"]);
}

/// A count that `items` (one word each) were lost at square 2, ranked
/// as the game ranks the units lost there.
fn lost(items: &[&str]) -> News {
    lost_at(items, 2, "lost at b 2")
}

fn lost_at(items: &[&str], square: u32, then: &str) -> News {
    let place = Place::Square(SquareId(square));
    let items = items.iter().map(|s| t(s)).collect();
    let count = Count::new(items, true, t(then), Rank(1, square));
    News::counting(Category::Alert, Subject::Lost(place), count)
}

#[test]
fn counts_wait_for_the_news_of_their_moment_and_come_in_the_order_of_their_ranks() {
    let mut h = Harness::new("en", Script::new());
    let v = &mut h.client.voice;
    v.news(lost_at(&["footman"], 3, "lost at c 1"), Policy::Speak);
    v.news(lost(&["archer"]), Policy::Speak);
    let place = Place::Square(SquareId(5));
    let count = Count::new(vec![t("farm")], false, t("neutralized at a 2"), Rank(0, 5));
    v.news(
        News::counting(Category::Alert, Subject::Neutralized(place), count),
        Policy::Speak,
    );
    v.news(lost_at(&["peasant"], 3, "lost at c 1"), Policy::Speak);
    run(&mut h, 1.0);
    assert!(h.spoken().is_empty());
    h.client.voice.news_complete();
    run(&mut h, 10.0);
    assert_eq!(
        h.spoken(),
        [
            "1 farm neutralized at a 2",
            "1 archer lost at b 2",
            "1 footman and 1 peasant lost at c 1"
        ]
    );
}

#[test]
fn newer_news_counts_what_the_unheard_news_about_its_subject_counted() {
    let mut h = Harness::new("en", Script::new());
    let v = &mut h.client.voice;
    info(v, "aaaaaaaaaa");
    v.news(lost(&["footman"]), Policy::Speak);
    v.news_complete();
    let gold = News::new(Category::Economy, t("10 gold")).about(Subject::Resource(0));
    v.news(gold, Policy::Speak);
    v.news(lost(&["archer", "footman"]), Policy::Speak);
    v.news_complete();
    run(&mut h, 6.0);
    // The count keeps its turn, before the gold.
    assert_eq!(
        h.spoken(),
        [
            "aaaaaaaaaa",
            "2 footman and 1 archer lost at b 2",
            "10 gold"
        ]
    );
    // Heard, it is not counted again.
    h.client.voice.news(lost(&["archer"]), Policy::Speak);
    h.client.voice.news_complete();
    run(&mut h, 3.0);
    assert_eq!(h.spoken()[3..], ["1 archer lost at b 2"]);
}

#[test]
fn a_count_of_more_than_two_kinds_is_said_as_one_number_when_brief() {
    let mut h = Harness::new("en", Script::new());
    let v = &mut h.client.voice;
    info(v, "aaaaaaaaaa");
    v.news(lost(&["footman", "archer"]), Policy::Speak);
    v.news_complete();
    v.news(lost(&["peasant"]), Policy::Speak);
    v.news_complete();
    run(&mut h, 6.0);
    assert_eq!(h.spoken(), ["aaaaaaaaaa", "3 lost at b 2"]);
}

#[test]
fn a_count_kept_unheard_goes_on_counting() {
    let mut h = Harness::new("en", Script::new());
    let v = &mut h.client.voice;
    v.news(lost(&["footman"]), Policy::Log);
    v.news_complete();
    v.news(lost(&["footman"]), Policy::Log);
    v.news_complete();
    assert_eq!(log(&h), [("2 footman lost at b 2".to_owned(), Heard::No)]);
}

#[test]
fn a_count_cut_off_is_replaced_by_a_newer_count_with_what_it_counted() {
    let mut h = Harness::new("en", Script::new());
    let trained = |items: &[&str]| {
        let items = items.iter().map(|s| t(s)).collect();
        let count = Count::new(items, false, t("trained"), Rank(0, 0));
        News::counting(Category::Production, Subject::ProductionDeferred, count)
    };
    h.client.voice.news(trained(&["footman"]), Policy::Speak);
    h.client.voice.news_complete();
    run(&mut h, 0.5);
    // Cut off, the count is given up, and the newer one counts it.
    h.client.voice.item(&t("x"));
    h.client.voice.news(trained(&["archer"]), Policy::Speak);
    h.client.voice.news_complete();
    run(&mut h, 6.0);
    assert_eq!(
        h.spoken(),
        ["1 footman trained", "x", "1 footman and 1 archer trained"]
    );
    assert_eq!(
        log(&h),
        [("1 footman and 1 archer trained".to_owned(), Heard::Yes)]
    );
}

#[test]
fn on_a_new_side_a_count_replaces_the_unheard_one_and_what_was_held_is_given_up() {
    let mut h = Harness::new("en", Script::new());
    let v = &mut h.client.voice;
    info(v, "aaaaaaaaaa");
    v.news(lost(&["footman"]), Policy::Speak);
    v.news_complete();
    v.news(lost_at(&["archer"], 3, "lost at c 1"), Policy::Speak);
    v.new_side();
    v.news(lost(&["peasant"]), Policy::Speak);
    v.news_complete();
    v.news(lost(&["peasant"]), Policy::Speak);
    v.news_complete();
    run(&mut h, 8.0);
    assert_eq!(h.spoken(), ["aaaaaaaaaa", "2 peasant lost at b 2"]);
}

#[test]
fn an_update_replaces_the_unheard_news_about_its_subject_and_is_not_news_alone() {
    let mut h = Harness::new("en", Script::new());
    let economy = |s: &str| News::new(Category::Economy, t(s));
    let v = &mut h.client.voice;
    info(v, "aaaaaaaaaa");
    v.news(
        economy("10 gold").about(Subject::Resource(0)),
        Policy::Speak,
    );
    v.news(
        economy("11 gold").updating(Subject::Resource(0)),
        Policy::Speak,
    );
    // Nothing about the wood waits: its update is dropped.
    v.news(
        economy("11 wood").updating(Subject::Resource(1)),
        Policy::Speak,
    );
    run(&mut h, 6.0);
    assert_eq!(h.spoken(), ["aaaaaaaaaa", "11 gold"]);
    // Heard, the gold is not news again until a count worth saying.
    h.client.voice.news(
        economy("12 gold").updating(Subject::Resource(0)),
        Policy::Speak,
    );
    run(&mut h, 3.0);
    assert_eq!(h.spoken(), ["aaaaaaaaaa", "11 gold"]);
    let texts: Vec<String> = log(&h).into_iter().map(|(s, _)| s).collect();
    assert_eq!(texts, ["aaaaaaaaaa", "11 gold"]);
}

#[test]
fn news_about_distinct_things_is_all_said_even_when_its_words_are_the_same() {
    let mut h = Harness::new("en", Script::new());
    let v = &mut h.client.voice;
    info(v, "aaaaaaaaaa");
    info(v, "peasant ready");
    info(v, "peasant ready");
    run(&mut h, 5.0);
    assert_eq!(h.spoken(), ["aaaaaaaaaa", "peasant ready", "peasant ready"]);
}

#[test]
fn news_waiting_a_long_time_is_still_said() {
    let mut h = Harness::new("en", Script::new());
    info(&mut h.client.voice, "aaaaaaaaaa");
    info(&mut h.client.voice, "bbbbb");
    // The screen reader goes on speaking for a minute.
    h.speech.report(Progress::Speaking);
    run(&mut h, 60.0);
    h.speech.report(Progress::Ended(SpeechEnd::Finished));
    h.client.voice.update();
    assert_eq!(h.spoken(), ["aaaaaaaaaa", "bbbbb"]);
}

const LONG: &str = "a message of fifty characters, said for 5 seconds";

#[test]
fn a_key_press_cuts_an_important_message_short_and_is_used_up() {
    let mut h = Harness::new("en", Script::new().at(0.5).tap(Key::Down));
    h.client.voice.important(&t(LONG));
    assert!(h.clock.now() < 1.0);
    assert!(h.client.input.get_keydowns().is_empty());
    // The message first stops whatever was being said.
    assert_eq!(
        h.speech.events(),
        [SpeechEvent::Stop, SpeechEvent::Speak(LONG.into())]
    );
}

#[test]
fn a_held_key_cuts_a_confirmation_short_and_its_press_and_repeats_stay_queued() {
    // The press and two repeats come between two looks at the keyboard.
    let script = Script::new()
        .repeat(0.02, 0.02)
        .at(0.55)
        .key_down(Key::Down)
        .at(0.595)
        .key_up(Key::Down);
    let mut h = Harness::new("en", script);
    h.client.voice.confirmation(&t(LONG));
    assert!(h.clock.now() < 1.0);
    assert_eq!(h.client.input.get_keydowns().len(), 3);
}

#[test]
fn in_a_game_a_message_said_now_does_not_wait_and_the_key_stays_for_the_game() {
    let mut h = Harness::new("en", Script::new().at(0.5).tap(Key::Down));
    h.client.voice.set_in_game(true);
    let before = h.clock.now();
    h.client.voice.confirmation(&t(LONG));
    h.client.voice.alert(&t(LONG));
    assert_eq!(h.clock.now(), before);
    assert_eq!(h.spoken(), [LONG, LONG]);
    assert!(h.client.voice.is_busy());
    run(&mut h, 1.0);
    assert_eq!(h.client.input.get_keydowns().len(), 1);
}

#[test]
fn the_end_of_a_game_gives_up_its_news_but_what_it_is_about() {
    let mut h = Harness::new("en", Script::new());
    let v = &mut h.client.voice;
    info(v, "said");
    info(v, "production");
    tell(v, Category::Scouting, "scouting");
    tell(v, Category::Story, "mission complete");
    tell(v, Category::System, "player quits");
    v.end_game();
    run(&mut h, 10.0);
    // The system news first, as it was ahead of the story.
    assert_eq!(h.spoken(), ["said", "player quits", "mission complete"]);
    assert_eq!(
        log(&h),
        [
            ("said".to_owned(), Heard::Yes),
            ("production".to_owned(), Heard::No),
            ("scouting".to_owned(), Heard::No),
            ("mission complete".to_owned(), Heard::Yes),
            ("player quits".to_owned(), Heard::Yes),
        ]
    );
}

#[test]
fn an_alert_being_said_when_the_game_ends_is_said_once() {
    let mut h = Harness::new("en", Script::new());
    let v = &mut h.client.voice;
    tell(v, Category::Alert, "alert at a 2");
    chat(v, "good game");
    run(&mut h, 0.3);
    h.client.voice.end_game();
    // The screen reader silences the alert: it is not said again.
    h.speech.report(Progress::Ended(SpeechEnd::Cancelled));
    run(&mut h, 5.0);
    assert_eq!(h.spoken(), ["alert at a 2", "good game"]);
}

#[test]
fn the_end_of_a_game_ends_a_walk_through_the_history() {
    let mut h = Harness::new("en", Script::new());
    for m in ["one", "two", "three"] {
        info(&mut h.client.voice, m);
    }
    run(&mut h, 3.0);
    h.client.voice.previous();
    h.client.voice.previous();
    h.client.voice.end_game();
    run(&mut h, 3.0);
    // "two" again from the history, and not "three" after it.
    assert_eq!(h.spoken(), ["one", "two", "three", "three", "two"]);
}

#[test]
fn a_message_said_from_the_history_when_the_game_ends_is_heard() {
    let mut h = Harness::new("en", Script::new());
    // Under the sound policy, words without a sound wait to be heard.
    let chime = || {
        let mut m = vec![MsgPart::Name("magic/conversion".into())];
        m.extend(t("bell"));
        News::new(Category::Production, m)
    };
    info(&mut h.client.voice, "one");
    run(&mut h, 1.0);
    // The bell's sound starts; the history goes back to "one", then says
    // the bell, still waiting, with its words.
    h.client.voice.news(chime(), Policy::Sound);
    h.client.voice.previous();
    while h.spoken().len() < 3 {
        run(&mut h, 0.1);
    }
    assert_eq!(h.spoken(), ["one", "one", "bell"]);
    h.client.voice.end_game();
    run(&mut h, 3.0);
    assert_eq!(
        log(&h),
        [
            ("one".to_owned(), Heard::Yes),
            ("magic/conversion bell".to_owned(), Heard::Yes)
        ]
    );
}

#[test]
fn a_key_press_does_not_cut_an_alert_and_is_dropped() {
    let mut h = Harness::new("en", Script::new().at(0.5).tap(Key::Down));
    h.client.voice.alert(&t(LONG));
    // 49 characters, one of them a digit counted 3 times: 5.1 s.
    assert!(h.clock.now() >= 5.1 - 1e-9, "{}", h.clock.now());
    assert!(h.client.input.get_keydowns().is_empty());
}

#[test]
fn the_history_replays_previous_and_next_messages() {
    let mut h = Harness::new("en", Script::new());
    for m in ["one", "two", "three"] {
        h.client.voice.important(&t(m));
    }
    let v = &mut h.client.voice;
    v.previous();
    v.previous();
    v.say_next(false);
    run(&mut h, 2.0);
    h.client.voice.previous();
    assert_eq!(
        h.spoken(),
        ["one", "two", "three", "three", "two", "three", "three"]
    );
}

#[test]
fn say_next_in_history_only_mode_does_not_skip_an_unsaid_message() {
    let mut h = Harness::new("en", Script::new());
    let v = &mut h.client.voice;
    info(v, "xxxxxxxxxx");
    info(v, "y");
    v.say_next(true);
    assert_eq!(h.spoken(), ["xxxxxxxxxx"]);
    h.client.voice.say_next(false);
    assert_eq!(h.spoken(), ["xxxxxxxxxx", "y"]);
}

#[test]
fn the_log_drops_only_its_oldest_message_past_its_limit() {
    let mut h = Harness::new("en", Script::new());
    for i in 0..LOG_LIMIT + 2 {
        h.client.voice.news(
            News::new(Category::Production, t(&format!("m{i}"))),
            Policy::Log,
        );
    }
    let log = log(&h);
    assert_eq!(log.len(), LOG_LIMIT);
    assert_eq!(log[0].0, "m2");
    assert_eq!(log[LOG_LIMIT - 1].0, format!("m{}", LOG_LIMIT + 1));
}

#[test]
fn the_log_is_trimmed_once_its_oldest_message_has_been_said() {
    let mut h = Harness::new("en", Script::new());
    info(&mut h.client.voice, "the oldest");
    for i in 0..LOG_LIMIT {
        h.client.voice.news(
            News::new(Category::Production, t(&format!("m{i}"))),
            Policy::Log,
        );
    }
    // Being said, the oldest message stays for now.
    assert_eq!(log(&h).len(), LOG_LIMIT + 1);
    run(&mut h, 2.0);
    let log = log(&h);
    assert_eq!(log.len(), LOG_LIMIT);
    assert_eq!(log[0].0, "m0");
}

#[test]
fn the_log_is_trimmed_once_its_oldest_message_is_skipped() {
    let mut h = Harness::new("en", Script::new());
    info(&mut h.client.voice, "the oldest");
    for i in 0..LOG_LIMIT {
        h.client.voice.news(
            News::new(Category::Production, t(&format!("m{i}"))),
            Policy::Log,
        );
    }
    h.client.voice.say_next(false);
    assert_eq!(log(&h).len(), LOG_LIMIT);
}

#[test]
fn chat_comes_after_the_message_being_said_and_before_the_unsaid_ones() {
    let mut h = Harness::new("en", Script::new());
    let v = &mut h.client.voice;
    info(v, "aaaaaaaaaa");
    info(v, "bbbbb");
    info(v, "ccccc");
    chat(v, "chat one");
    chat(v, "chat two");
    // The message being said is not cut.
    assert_eq!(h.spoken(), ["aaaaaaaaaa"]);
    run(&mut h, 6.0);
    assert_eq!(
        h.spoken(),
        ["aaaaaaaaaa", "chat one", "chat two", "bbbbb", "ccccc"]
    );
}

#[test]
fn identical_chat_lines_are_all_said_and_an_idle_voice_says_chat_at_once() {
    let mut h = Harness::new("en", Script::new());
    chat(&mut h.client.voice, "hello");
    assert_eq!(h.spoken(), ["hello"]);
    chat(&mut h.client.voice, "hello");
    chat(&mut h.client.voice, "hello");
    info(&mut h.client.voice, "info");
    run(&mut h, 6.0);
    assert_eq!(h.spoken(), ["hello", "hello", "hello", "info"]);
}

#[test]
fn a_finished_report_starts_the_next_queued_message_without_waiting_for_the_estimate() {
    let mut h = Harness::new("en", Script::new());
    info(&mut h.client.voice, "aaaaaaaaaa");
    info(&mut h.client.voice, "bbbbb");
    h.clock.advance(0.1);
    h.client.voice.update();
    assert_eq!(h.spoken(), ["aaaaaaaaaa"]);
    // The screen reader says it has finished, 0.9 s before the estimate.
    h.speech.report(Progress::Ended(SpeechEnd::Finished));
    h.client.voice.update();
    assert_eq!(h.spoken(), ["aaaaaaaaaa", "bbbbb"]);
}

#[test]
fn a_report_that_speech_goes_on_keeps_the_next_message_waiting_past_the_estimate() {
    let mut h = Harness::new("en", Script::new());
    info(&mut h.client.voice, "aaaaaaaaaa");
    info(&mut h.client.voice, "bbbbb");
    h.speech.report(Progress::Speaking);
    run(&mut h, 2.0);
    assert_eq!(h.spoken(), ["aaaaaaaaaa"]);
    h.speech.report(Progress::Ended(SpeechEnd::Finished));
    h.client.voice.update();
    assert_eq!(h.spoken(), ["aaaaaaaaaa", "bbbbb"]);
}

#[test]
fn a_message_cancelled_at_the_screen_reader_is_unheard_and_not_repeated() {
    let mut h = Harness::new("en", Script::new());
    info(&mut h.client.voice, "aaaaaaaaaa");
    info(&mut h.client.voice, "bbbbb");
    h.clock.advance(0.5);
    h.client.voice.update();
    // The player silences it at the screen reader; the key also reaches
    // the game, which says an item before the voice update.
    h.speech.report(Progress::Ended(SpeechEnd::Cancelled));
    h.client.voice.item(&t("x"));
    run(&mut h, 2.0);
    assert_eq!(h.spoken(), ["aaaaaaaaaa", "x", "bbbbb"]);
    // The player stopped it: what did I miss finds it.
    let heard: Vec<Heard> = log(&h).into_iter().map(|(_, h)| h).collect();
    assert_eq!(heard, [Heard::No, Heard::Yes]);
    assert_eq!(said(&mut h, Voice::unheard), "production 1");
}

#[test]
fn a_message_the_screen_reader_never_told_was_heard_stays_unheard() {
    for told in [Progress::Speaking, Progress::Ended(SpeechEnd::Unsure)] {
        let mut h = Harness::new("en", Script::new());
        let parts = vec![
            MsgPart::literal("barracks 1"),
            MsgPart::Name("ambience/path".into()),
            MsgPart::literal("complete"),
        ];
        let news = News::new(Category::Production, parts);
        h.client.voice.news(news, Policy::Speak);
        h.speech.report(told);
        run(&mut h, 30.0);
        assert_eq!(log(&h)[0].1, Heard::No, "{told:?}");
        // Walked back to, it is still not heard. Its other parts are said.
        h.client.voice.previous();
        h.speech.report(told);
        run(&mut h, 30.0);
        assert_eq!(log(&h)[0].1, Heard::No, "{told:?}");
        assert_eq!(
            h.spoken(),
            ["barracks 1", "complete", "barracks 1", "complete"]
        );
    }
}

#[test]
fn a_story_line_that_the_screen_reader_silences_every_time_is_given_up() {
    let mut h = Harness::new("en", Script::new());
    let v = &mut h.client.voice;
    let lines = ["Nicely done!", "Victory!"].map(|line| {
        v.news(News::new(Category::Story, t(line)), Policy::Speak)
            .unwrap()
    });
    v.wait_for_story(&lines);
    for _ in 0..3 {
        h.speech.report(Progress::Ended(SpeechEnd::Cancelled));
        h.client.voice.update();
    }
    // An answer starts the count again, also when its key made the screen
    // reader silence the line first.
    h.speech.report(Progress::Ended(SpeechEnd::Cancelled));
    h.client.voice.item(&t("x"));
    for _ in 0..5 {
        h.speech.report(Progress::Ended(SpeechEnd::Cancelled));
        h.client.voice.update();
    }
    let mut expected = vec!["Nicely done!"; 4];
    expected.push("x");
    expected.extend(["Nicely done!"; 4]);
    expected.push("Victory!");
    assert_eq!(h.spoken(), expected);
    // It stays in the log, unheard, and the rest of the story is told.
    run(&mut h, 5.0);
    assert!(h.client.voice.story_is_told());
    assert_eq!(
        log(&h),
        [
            ("Nicely done!".to_owned(), Heard::No),
            ("Victory!".to_owned(), Heard::Yes),
        ]
    );
}

#[test]
fn news_queued_while_an_item_is_said_is_said_after_the_next_item() {
    let mut h = Harness::new("en", Script::new());
    h.client.voice.item(&t("a long description of 30 chars"));
    run(&mut h, 0.5);
    info(&mut h.client.voice, "alert line");
    run(&mut h, 1.0);
    // As arrowing to the next square does.
    h.client.voice.item(&t("next"));
    run(&mut h, 10.0);
    assert_eq!(
        h.spoken(),
        ["a long description of 30 chars", "next", "alert line"]
    );
}

#[test]
fn news_cut_off_is_not_said_again_and_what_did_i_miss_counts_it() {
    let mut h = Harness::new("en", Script::new());
    info(&mut h.client.voice, "news of thirty characters, 3 s");
    info(&mut h.client.voice, "more");
    run(&mut h, 1.5);
    // An arrow key's answer.
    h.client.voice.item(&t("x"));
    run(&mut h, 10.0);
    assert_eq!(h.spoken(), ["news of thirty characters, 3 s", "x", "more"]);
    assert_eq!(said(&mut h, Voice::unheard), "production 1");
    assert_eq!(
        said(&mut h, Voice::unheard),
        "news of thirty characters, 3 s"
    );
}

#[test]
fn news_cut_off_by_the_history_is_not_said_again() {
    let mut h = Harness::new("en", Script::new());
    info(&mut h.client.voice, "one");
    run(&mut h, 1.0);
    info(&mut h.client.voice, "news of thirty characters, 3 s");
    run(&mut h, 0.5);
    // F5, then an arrow key's answer ends the walk.
    h.client.voice.previous();
    h.client.voice.item(&t("x"));
    run(&mut h, 10.0);
    assert_eq!(
        h.spoken(),
        ["one", "news of thirty characters, 3 s", "one", "x"]
    );
    assert_eq!(said(&mut h, Voice::unheard), "production 1");
}

/// An attack on square 2, spoken.
fn attack(s: &str) -> News {
    let place = Place::Square(SquareId(2));
    News::new(Category::Alert, t(s)).about(Subject::Attack(place))
}

#[test]
fn an_alert_cut_off_is_said_once_more_and_a_newer_one_once_more_again() {
    let mut h = Harness::new("en", Script::new());
    h.client
        .voice
        .news(attack("alert of thirty characters, 3 s"), Policy::Speak);
    for answer in ["x", "y"] {
        run(&mut h, 1.0);
        h.client.voice.item(&t(answer));
    }
    run(&mut h, 10.0);
    assert_eq!(
        h.spoken(),
        [
            "alert of thirty characters, 3 s",
            "x",
            "alert of thirty characters, 3 s",
            "y"
        ]
    );
    // A new attack on the same square is new news: cut off, it too is said
    // once more.
    h.client
        .voice
        .news(attack("a second attack, 3 seconds long"), Policy::Speak);
    run(&mut h, 1.0);
    h.client.voice.item(&t("z"));
    run(&mut h, 10.0);
    assert_eq!(
        h.spoken()[4..],
        [
            "a second attack, 3 seconds long",
            "z",
            "a second attack, 3 seconds long"
        ]
    );
}

#[test]
fn an_alert_is_said_before_the_production_news_waiting() {
    let mut h = Harness::new("en", Script::new());
    let v = &mut h.client.voice;
    for m in ["p1 being said", "p2", "p3", "p4"] {
        info(v, m);
    }
    tell(v, Category::Alert, "under attack");
    run(&mut h, 10.0);
    assert_eq!(
        h.spoken(),
        ["p1 being said", "under attack", "p2", "p3", "p4"]
    );
}

#[test]
fn silence_gives_up_the_message_being_said_and_the_news_waiting() {
    let mut h = Harness::new("en", Script::new());
    for m in ["aaaaaaaaaa", "bbbbb", "ccccc"] {
        info(&mut h.client.voice, m);
    }
    run(&mut h, 0.5);
    h.client.voice.silence();
    run(&mut h, 3.0);
    assert_eq!(h.spoken(), ["aaaaaaaaaa"]);
    assert_eq!(said(&mut h, Voice::unheard), "production 3");
    // New news is said.
    info(&mut h.client.voice, "new");
    run(&mut h, 3.0);
    assert_eq!(h.spoken()[1..], ["production 3", "new"]);
}

/// The game of 17 November in short, on the speech device that guesses
/// the end of speech: news waits, and a key cuts what is said every 2
/// seconds for 60 seconds. An attack comes after 10 seconds.
#[test]
fn news_cut_off_by_a_key_every_two_seconds_never_starts_a_third_time() {
    let mut h = Harness::new("en", Script::new());
    let v = &mut h.client.voice;
    for m in ["1 gold mine and 1 wood at m 2", "1 gold mine at e 7"] {
        tell(v, Category::Scouting, m);
    }
    for m in ["town hall 2 complete", "peasant 3 ready", "farm 2 complete"] {
        info(v, m);
    }
    for i in 0..30 {
        if i == 5 {
            h.client
                .voice
                .news(attack("alert at c 3, under attack"), Policy::Speak);
        }
        run(&mut h, 2.0);
        h.client.voice.item(&t("x"));
    }
    run(&mut h, 10.0);
    let spoken: Vec<String> = h.spoken().into_iter().filter(|s| s != "x").collect();
    let starts = |m: &str| spoken.iter().filter(|s| *s == m).count();
    for m in &spoken {
        let expected = if m.starts_with("alert at") { 2 } else { 1 };
        assert_eq!(starts(m), expected, "{m}: {spoken:?}");
    }
    assert_eq!(
        spoken,
        [
            "1 gold mine and 1 wood at m 2",
            "town hall 2 complete",
            "peasant 3 ready",
            "farm 2 complete",
            "1 gold mine at e 7",
            "alert at c 3, under attack",
            "alert at c 3, under attack"
        ]
    );
}

/// A harness whose log holds, unheard: production "p1", alert "a1" at
/// square 1, production "p2", alert "a2" at square 2, chat "c1".
fn unheard_news() -> Harness {
    let mut h = Harness::new("en", Script::new());
    let v = &mut h.client.voice;
    let alert = |s: &str, square: u32| News::new(Category::Alert, t(s)).at(Some(SquareId(square)));
    v.news(News::new(Category::Production, t("p1")), Policy::Log);
    v.news(alert("a1", 1), Policy::Log);
    v.news(News::new(Category::Production, t("p2")), Policy::Log);
    v.news(alert("a2", 2), Policy::Log);
    v.news(News::new(Category::Chat, t("c1")), Policy::Log);
    h
}

/// What the voice says when `f` is done to it.
fn said<T>(h: &mut Harness, f: impl FnOnce(&mut Voice) -> T) -> String {
    let from = h.utterances().len();
    f(&mut h.client.voice);
    h.said_since(from).join(" | ")
}

#[test]
fn what_did_i_miss_counts_the_unheard_news_by_category_then_says_it_newest_alert_first() {
    let mut h = unheard_news();
    // Heard news does not count.
    tell(&mut h.client.voice, Category::Scouting, "s1");
    run(&mut h, 1.0);
    assert_eq!(
        said(&mut h, Voice::unheard),
        "alert 2 , production 2 , chat 1"
    );
    assert_eq!(said(&mut h, Voice::unheard), "a2");
    assert_eq!(said(&mut h, Voice::unheard), "p1");
    assert_eq!(said(&mut h, Voice::unheard), "a1");
    assert_eq!(said(&mut h, Voice::unheard), "p2");
    assert_eq!(said(&mut h, Voice::unheard), "c1");
    assert_eq!(said(&mut h, Voice::unheard), "nothing!");
    assert_eq!(said(&mut h, Voice::unheard), "nothing!");
    assert!(log(&h).iter().all(|(_, heard)| *heard == Heard::Yes));
}

#[test]
fn another_answer_makes_what_did_i_miss_count_again() {
    let mut h = unheard_news();
    assert_eq!(
        said(&mut h, Voice::unheard),
        "alert 2 , production 2 , chat 1"
    );
    assert_eq!(said(&mut h, Voice::unheard), "a2");
    h.client.voice.item(&t("a square"));
    assert_eq!(
        said(&mut h, Voice::unheard),
        "alert 1 , production 2 , chat 1"
    );
    assert_eq!(said(&mut h, Voice::unheard), "a1");
}

#[test]
fn the_review_keys_walk_one_category_and_say_the_category_when_it_changes() {
    let mut h = unheard_news();
    // Alerts first.
    assert_eq!(said(&mut h, Voice::review_previous), "a2");
    assert_eq!(said(&mut h, Voice::review_previous), "a1");
    assert_eq!(said(&mut h, Voice::review_previous), "a1");
    assert_eq!(said(&mut h, Voice::review_next), "a2");
    assert_eq!(said(&mut h, Voice::review_next), "a2");
    assert_eq!(said(&mut h, Voice::review_category), "production");
    assert_eq!(said(&mut h, Voice::review_previous), "p2");
    assert_eq!(said(&mut h, Voice::review_previous), "p1");
    assert_eq!(said(&mut h, Voice::review_category), "economy");
    assert_eq!(said(&mut h, Voice::review_previous), "economy nothing!");
    // What was reviewed is heard.
    assert_eq!(said(&mut h, Voice::unheard), "chat 1");
}

#[test]
fn each_policy_does_what_it_says() {
    let mut h = Harness::new("en", Script::new());
    // The chat sound is a recorded sound, before the line.
    let line = || {
        let mut m = vec![MsgPart::Name("magic/conversion".into())];
        m.extend(t("hello"));
        News::new(Category::Chat, m)
    };
    assert_eq!(
        said(&mut h, |v| v.news(line(), Policy::Speak)),
        "<magic/conversion> hello"
    );
    run(&mut h, 2.0);
    assert_eq!(
        said(&mut h, |v| v.news(line(), Policy::Sound)),
        "<magic/conversion>"
    );
    run(&mut h, 2.0);
    // Words without a sound are kept silently under the sound policy.
    let words = || News::new(Category::Chat, t("bye"));
    assert_eq!(said(&mut h, |v| v.news(words(), Policy::Sound)), "");
    assert_eq!(said(&mut h, |v| v.news(line(), Policy::Log)), "");
    assert_eq!(said(&mut h, |v| v.news(line(), Policy::Drop)), "");
    run(&mut h, 2.0);
    assert_eq!(
        log(&h),
        [
            ("magic/conversion hello".to_owned(), Heard::Yes),
            ("magic/conversion hello".to_owned(), Heard::No),
            ("bye".to_owned(), Heard::No),
            ("magic/conversion hello".to_owned(), Heard::No),
        ]
    );
}

#[test]
fn a_cut_scene_message_not_spoken_does_not_wait() {
    let mut h = Harness::new("en", Script::new());
    let before = h.clock.now();
    let story = || News::new(Category::Story, t(LONG));
    h.client.voice.tell_now(vec![story()], Policy::Log);
    assert_eq!(h.clock.now(), before);
    assert_eq!(h.spoken(), Vec::<String>::new());
    h.client.voice.tell_now(vec![story()], Policy::Speak);
    assert!(h.clock.now() >= before + 5.0);
    assert_eq!(
        log(&h),
        [(LONG.to_owned(), Heard::No), (LONG.to_owned(), Heard::Yes)]
    );
}

/// A cut scene's lines, each said for 2 to 3 seconds.
const SCENE: [&str; 3] = [
    "the first line of the scene",
    "then the second line",
    "and the last line",
];

fn play_scene(h: &mut Harness) {
    let lines = SCENE.map(MsgPart::literal).to_vec();
    h.client.play_sequence(&lines);
}

#[test]
fn escape_skips_the_rest_of_a_cut_scene_which_stays_in_the_log_unheard() {
    let mut h = Harness::new("en", Script::new().at(0.5).tap(Key::Escape));
    play_scene(&mut h);
    assert_eq!(h.spoken(), [SCENE[0]]);
    assert_eq!(
        log(&h),
        [
            (SCENE[0].to_owned(), Heard::Yes),
            (SCENE[1].to_owned(), Heard::No),
            (SCENE[2].to_owned(), Heard::No),
        ]
    );
}

#[test]
fn another_key_skips_one_line_of_a_cut_scene() {
    let mut h = Harness::new("en", Script::new().at(0.5).tap(Key::Space));
    play_scene(&mut h);
    assert_eq!(h.spoken(), SCENE);
    assert!(log(&h).iter().all(|(_, heard)| *heard == Heard::Yes));
}

#[test]
fn news_of_an_earlier_game_is_not_replaced_by_a_new_games() {
    let mut h = Harness::new("en", Script::new());
    let gold = |s: &str| News::new(Category::Economy, t(s)).about(Subject::Resource(0));
    let v = &mut h.client.voice;
    v.news(gold("10 gold"), Policy::Log);
    // The queue given up does not end the game.
    v.silence();
    v.news(gold("11 gold"), Policy::Log);
    v.start_game();
    v.news(gold("20 gold"), Policy::Log);
    let texts: Vec<String> = log(&h).into_iter().map(|(s, _)| s).collect();
    assert_eq!(texts, ["11 gold", "20 gold"]);
}

#[test]
fn the_copy_key_copies_the_message_under_review_until_another_answer() {
    let mut h = unheard_news();
    assert_eq!(said(&mut h, Voice::review_previous), "a2");
    assert_eq!(said(&mut h, Voice::review_previous), "a1");
    // News said since does not take the place of the message under review.
    info(&mut h.client.voice, "p3");
    run(&mut h, 1.0);
    let mut copied = None;
    assert_eq!(said(&mut h, |v| copied = v.copy()), "copied");
    assert_eq!(copied.as_deref(), Some("a1"));
    // The review goes on after a copy.
    assert_eq!(said(&mut h, |v| copied = v.copy()), "copied");
    assert_eq!(copied.as_deref(), Some("a1"));
    // An answer to another key ends it: the message said last is copied.
    h.client.voice.item(&t("a square"));
    assert_eq!(said(&mut h, |v| copied = v.copy()), "copied");
    assert_eq!(copied.as_deref(), Some("p3"));
}

#[test]
fn a_prompt_ends_a_review_for_the_copy_key() {
    let mut h = unheard_news();
    assert_eq!(said(&mut h, Voice::review_previous), "a2");
    h.client.voice.menu(&t("enter a command"));
    assert_eq!(h.client.voice.copy().as_deref(), Some("enter a command"));
}

#[test]
fn the_copy_key_copies_the_words_said_even_once_newer_news_replaced_them() {
    let mut h = Harness::new("en", Script::new());
    let gold = |s: &str| News::new(Category::Economy, t(s)).about(Subject::Resource(0));
    h.client.voice.news(gold("10 gold"), Policy::Speak);
    run(&mut h, 0.3);
    // Cut off, the count stays unheard, and the newer one takes its place.
    h.client.voice.item(&t("x"));
    h.client.voice.news(gold("20 gold"), Policy::Speak);
    assert_eq!(h.client.voice.copy().as_deref(), Some("10 gold"));
}

#[test]
fn the_copy_key_copies_what_the_history_and_what_did_i_miss_said() {
    let mut h = unheard_news();
    assert_eq!(
        said(&mut h, Voice::unheard),
        "alert 2 , production 2 , chat 1"
    );
    assert_eq!(said(&mut h, Voice::unheard), "a2");
    assert_eq!(h.client.voice.copy().as_deref(), Some("a2"));
    assert_eq!(said(&mut h, Voice::previous), "c1");
    assert_eq!(h.client.voice.copy().as_deref(), Some("c1"));
}

#[test]
fn the_copy_key_copies_the_words_said_without_the_recorded_sounds() {
    let mut h = Harness::new("en", Script::new());
    // The first part is a recorded sound, and the last is said as words.
    let parts = vec![
        MsgPart::Name("ambience/path".into()),
        MsgPart::literal("orc"),
        MsgPart::Name("single_player".into()),
    ];
    h.client.voice.important(&parts);
    let expected = format!("orc {}", h.text("single_player"));
    assert_eq!(h.client.voice.copy(), Some(expected));
}

#[test]
fn with_nothing_said_the_copy_key_says_nothing() {
    let mut h = Harness::new("en", Script::new());
    h.client.voice.item(&t("an answer, not kept"));
    let mut copied = Some(String::new());
    assert_eq!(said(&mut h, |v| copied = v.copy()), "nothing!");
    assert_eq!(copied, None);
}

#[test]
fn in_a_game_control_shift_c_puts_the_reviewed_chat_line_on_the_clipboard() {
    let script = Script::new().keep_open();
    let mut h = Harness::new("en", script);
    let mut g = h.start_training("jl1", &["easy"], 1);
    h.run_until_turn(&mut g, 2);
    g.game.execute_command(&mut h.client, "p");
    chat(&mut h.client.voice, "meet me at 203.0.113.7");
    chat(&mut h.client.voice, "on my way");
    h.run_until_voice_idle(&mut g);
    for _ in 0..4 {
        h.key(&mut g, Key::Slash, Mods::NONE);
    }
    assert_eq!(h.key(&mut g, Key::Comma, Mods::NONE), ["on my way"]);
    assert_eq!(
        h.key(&mut g, Key::Comma, Mods::NONE),
        ["meet me at 203.0.113.7"]
    );
    assert_eq!(
        h.key(
            &mut g,
            Key::C,
            Mods {
                ctrl: true,
                shift: true,
                alt: false
            }
        ),
        ["copied"]
    );
    assert_eq!(
        h.desktop
            .clipboard
            .lock()
            .unwrap()
            .last()
            .map(String::as_str),
        Some("meet me at 203.0.113.7")
    );
}
