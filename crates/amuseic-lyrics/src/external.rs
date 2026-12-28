// Adapted from YouLyPlus (https://github.com/ibratabian17/YouLyPlus), licensed under Apache-2.0.

use std::collections::HashMap;

use regex::Regex;
use serde_json::Value;

use crate::parser::{
    BackgroundVocal, LyricLine, LyricVerse, LyricWord, LyricsTiming, ParseOptions, ParsedLyrics,
    parse_lyrics_with_options,
};
use crate::youly::romanizer::apply_offline_romanization;

fn wrap_single_verse(lines: &[LyricLine], timing: LyricsTiming) -> Vec<LyricVerse> {
    if lines.is_empty() {
        return Vec::new();
    }
    let begin_ms = if timing == LyricsTiming::None {
        0
    } else {
        lines.first().map(|l| l.begin_ms).unwrap_or(0)
    };
    let end_ms = if timing == LyricsTiming::None {
        0
    } else {
        lines.last().map(|l| l.end_ms).unwrap_or(0)
    };
    vec![LyricVerse {
        begin_ms,
        end_ms,
        part_type: String::new(),
        lines: lines.to_vec(),
    }]
}

fn finalize_parsed(mut parsed: ParsedLyrics, opts: &ParseOptions) -> Option<ParsedLyrics> {
    if parsed.lines.is_empty() {
        return None;
    }
    if parsed.verses.is_empty() {
        parsed.verses = wrap_single_verse(&parsed.lines, parsed.timing);
    }
    if opts.offline_romanization
        && !parsed.has_transliterations
        && apply_offline_romanization(&mut parsed.lines, &mut parsed.verses)
    {
        parsed.has_transliterations = true;
        if parsed.is_transliteration_automatically_created.is_none() {
            parsed.is_transliteration_automatically_created = Some(true);
        }
    }
    Some(parsed)
}

fn val_u64(v: Option<&Value>) -> u64 {
    let Some(v) = v else { return 0 };
    if let Some(u) = v.as_u64() {
        u
    } else if let Some(f) = v.as_f64() {
        f.max(0.0).round() as u64
    } else if let Some(s) = v.as_str() {
        s.trim().parse::<f64>().unwrap_or(0.0).max(0.0).round() as u64
    } else {
        0
    }
}

fn is_musical_filler(s: &str) -> bool {
    let t = s.trim();
    t.is_empty() || t == "♪" || t == "♪♪" || t == "♫" || t == "♫♫"
}

fn build_translit_words_from_syllabus(
    words: &[LyricWord],
    rom_texts: &[Option<String>],
) -> Vec<LyricWord> {
    if words.is_empty()
        || !rom_texts
            .iter()
            .any(|r| r.as_deref().is_some_and(|s| !s.trim().is_empty()))
    {
        return Vec::new();
    }
    words
        .iter()
        .enumerate()
        .map(|(i, w)| {
            let raw = rom_texts
                .get(i)
                .and_then(|o| o.as_deref())
                .unwrap_or(&w.content);
            let has_ws = raw.ends_with(char::is_whitespace) || w.has_trailing_whitespace;
            LyricWord {
                begin_ms: w.begin_ms,
                end_ms: w.end_ms,
                part_type: w.part_type.clone(),
                content: raw.trim_end().to_owned(),
                has_trailing_whitespace: has_ws,
            }
        })
        .collect()
}

/// Convert legacy KPoe v1 flat syllable segments (`isLineEnding: 1`) into v2 grouped line objects.
fn convert_kpoe_v1_to_v2(lyrics_arr: &[Value]) -> Vec<Value> {
    let mut grouped: Vec<Value> = Vec::new();
    let mut current_text = String::new();
    let mut current_syllabus: Vec<Value> = Vec::new();
    let mut current_element: Option<Value> = None;

    let flush_group = |grouped: &mut Vec<Value>,
                       current_text: &mut String,
                       current_syllabus: &mut Vec<Value>,
                       current_element: &mut Option<Value>| {
        if current_syllabus.is_empty() {
            return;
        }
        let mut earliest = u64::MAX;
        let mut latest_end = 0u64;
        for syl in current_syllabus.iter() {
            let t = val_u64(syl.get("time"));
            let d = val_u64(syl.get("duration"));
            if t < earliest {
                earliest = t;
            }
            let end = t.saturating_add(d);
            if end > latest_end {
                latest_end = end;
            }
        }
        let time = if earliest == u64::MAX { 0 } else { earliest };
        let duration = latest_end.saturating_sub(time);
        let text = current_text.trim().to_owned();
        let element = current_element
            .take()
            .unwrap_or_else(|| serde_json::json!({ "key": "", "songPart": "", "singer": "" }));
        grouped.push(serde_json::json!({
            "time": time,
            "duration": duration,
            "text": text,
            "syllabus": std::mem::take(current_syllabus),
            "element": element,
        }));
        current_text.clear();
    };

    for segment in lyrics_arr {
        if current_element.is_none() {
            current_element =
                Some(segment.get("element").cloned().unwrap_or_else(
                    || serde_json::json!({ "key": "", "songPart": "", "singer": "" }),
                ));
        }
        let seg_text = segment.get("text").and_then(Value::as_str).unwrap_or("");
        current_text.push_str(seg_text);

        let is_bg = segment
            .get("element")
            .and_then(|e| e.get("isBackground"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut syl_entry = serde_json::json!({
            "time": val_u64(segment.get("time")),
            "duration": val_u64(segment.get("duration")),
            "text": seg_text,
        });
        if is_bg {
            syl_entry["isBackground"] = Value::Bool(true);
        }
        current_syllabus.push(syl_entry);

        let is_line_ending = segment.get("isLineEnding").is_some_and(|v| {
            v.as_u64() == Some(1) || v.as_bool() == Some(true) || v.as_str() == Some("1")
        });
        if is_line_ending {
            flush_group(
                &mut grouped,
                &mut current_text,
                &mut current_syllabus,
                &mut current_element,
            );
        }
    }

    flush_group(
        &mut grouped,
        &mut current_text,
        &mut current_syllabus,
        &mut current_element,
    );
    grouped
}

pub fn parse_kpoe_json(json_str: &str, opts: &ParseOptions) -> Option<ParsedLyrics> {
    let root: Value = serde_json::from_str(json_str).ok()?;
    let raw_lyrics_arr = root.get("lyrics").and_then(Value::as_array)?;
    if raw_lyrics_arr.is_empty() {
        return None;
    }

    let raw_type = root
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_v1_syllable = raw_type != "line"
        && (raw_type == "syllable"
            || raw_lyrics_arr
                .iter()
                .any(|item| item.get("isLineEnding").is_some() && item.get("syllabus").is_none()));
    let converted_v2: Vec<Value>;
    let lyrics_arr: &[Value] = if is_v1_syllable {
        converted_v2 = convert_kpoe_v1_to_v2(raw_lyrics_arr);
        &converted_v2
    } else {
        raw_lyrics_arr.as_slice()
    };
    if lyrics_arr.is_empty() {
        return None;
    }

    let mut timing = match raw_type.as_str() {
        "word" | "syllable" => LyricsTiming::Word,
        "line" => LyricsTiming::Line,
        "none" => LyricsTiming::None,
        _ => LyricsTiming::Line,
    };

    let meta = root.get("metadata").unwrap_or(&Value::Null);
    let lang = meta
        .get("language")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let source_name = meta
        .get("source")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let source_url = meta
        .get("sourceUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let songwriters: Vec<String> = meta
        .get("songWriters")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let song_parts: Vec<String> = meta
        .get("songParts")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|p| {
                    p.get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_owned()
                })
                .collect()
        })
        .unwrap_or_default();

    let mut agent_types: HashMap<String, String> = HashMap::new();
    let mut agents: Vec<String> = Vec::new();
    if let Some(obj) = meta.get("agents").and_then(Value::as_object) {
        for (k, v) in obj {
            let t = v
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("person")
                .to_owned();
            agents.push(k.clone());
            agent_types.insert(k.clone(), t);
        }
    }

    let mut lines = Vec::with_capacity(lyrics_arr.len());
    let mut has_any_syllabus = false;
    let mut has_translations = false;
    let mut has_transliterations = false;
    let mut max_end_ms = 0u64;

    for (idx, item) in lyrics_arr.iter().enumerate() {
        let begin_ms = val_u64(item.get("time"));
        let dur_ms = val_u64(item.get("duration"));
        let end_ms = begin_ms.saturating_add(dur_ms);
        if end_ms > max_end_ms {
            max_end_ms = end_ms;
        }

        let elem = item.get("element").unwrap_or(&Value::Null);
        let agent = elem
            .get("singer")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if !agent.is_empty() && !agents.contains(&agent) {
            agents.push(agent.clone());
            agent_types
                .entry(agent.clone())
                .or_insert_with(|| "person".to_owned());
        }
        let part_type = elem
            .get("songPart")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                elem.get("songPartIndex")
                    .and_then(Value::as_u64)
                    .and_then(|i| song_parts.get(i as usize))
                    .filter(|s| !s.is_empty())
                    .cloned()
            })
            .unwrap_or_default();

        let mut fg_words = Vec::new();
        let mut bg_words = Vec::new();
        let mut fg_rom_texts: Vec<Option<String>> = Vec::new();
        let mut bg_rom_texts: Vec<Option<String>> = Vec::new();
        let mut fg_text_parts = Vec::new();
        let mut bg_text_parts = Vec::new();

        if let Some(syl_arr) = item.get("syllabus").and_then(Value::as_array) {
            if !syl_arr.is_empty() {
                has_any_syllabus = true;
            }
            for syl in syl_arr {
                let raw_text = syl.get("text").and_then(Value::as_str).unwrap_or("");
                let s_begin = val_u64(syl.get("time"));
                let s_dur = val_u64(syl.get("duration"));
                let s_end = s_begin.saturating_add(s_dur.max(1));
                let is_bg = syl
                    .get("isBackground")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let rom_opt = syl
                    .get("romanizedText")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned);
                let has_ws = raw_text.ends_with(char::is_whitespace);
                let trimmed = raw_text.trim_end();
                let word = LyricWord {
                    begin_ms: s_begin,
                    end_ms: s_end,
                    part_type: part_type.clone(),
                    content: trimmed.to_owned(),
                    has_trailing_whitespace: has_ws,
                };
                if is_bg {
                    bg_text_parts.push(raw_text);
                    bg_words.push(word);
                    bg_rom_texts.push(rom_opt);
                } else {
                    fg_text_parts.push(raw_text);
                    fg_words.push(word);
                    fg_rom_texts.push(rom_opt);
                }
            }
        }

        let raw_line_text = item.get("text").and_then(Value::as_str).unwrap_or("");
        let content = if !fg_text_parts.is_empty() {
            fg_text_parts.concat().trim().to_owned()
        } else {
            raw_line_text.trim().to_owned()
        };

        let mut bg_translation: Option<String> = None;
        let translation = match item.get("translation") {
            Some(Value::String(s)) if !s.trim().is_empty() => {
                has_translations = true;
                Some(s.trim().to_owned())
            }
            Some(Value::Object(o)) => {
                bg_translation = o
                    .get("backgroundText")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                o.get("text")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        has_translations = true;
                        s.to_owned()
                    })
            }
            _ => None,
        };

        let mut transliteration = build_translit_words_from_syllabus(&fg_words, &fg_rom_texts);
        let mut bg_transliteration = build_translit_words_from_syllabus(&bg_words, &bg_rom_texts);

        if transliteration.is_empty()
            && let Some(tsyl) = item
                .get("transliteration")
                .and_then(|t| t.get("syllabus"))
                .and_then(Value::as_array)
            && tsyl.len() == fg_words.len()
            && !fg_words.is_empty()
        {
            let texts: Vec<Option<String>> = tsyl
                .iter()
                .map(|s| s.get("text").and_then(Value::as_str).map(str::to_owned))
                .collect();
            transliteration = build_translit_words_from_syllabus(&fg_words, &texts);
        }

        let transliteration_text = item
            .get("transliteration")
            .and_then(|t| t.as_str().or_else(|| t.get("text").and_then(Value::as_str)))
            .or_else(|| item.get("romanizedText").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                if !transliteration.is_empty() {
                    let mut joined = String::new();
                    for w in &transliteration {
                        joined.push_str(&w.content);
                        if w.has_trailing_whitespace {
                            joined.push(' ');
                        }
                    }
                    let t = joined.trim().to_owned();
                    if t.is_empty() { None } else { Some(t) }
                } else {
                    None
                }
            });

        if transliteration_text.is_some() || !transliteration.is_empty() {
            has_transliterations = true;
        }

        let bg_transliteration_text = if !bg_transliteration.is_empty() {
            let mut joined = String::new();
            for w in &bg_transliteration {
                joined.push_str(&w.content);
                if w.has_trailing_whitespace {
                    joined.push(' ');
                }
            }
            let t = joined.trim().to_owned();
            if t.is_empty() { None } else { Some(t) }
        } else {
            None
        };

        let bg = if !bg_words.is_empty() {
            let bg_begin = bg_words
                .iter()
                .map(|w| w.begin_ms)
                .min()
                .unwrap_or(begin_ms);
            let bg_end = bg_words.iter().map(|w| w.end_ms).max().unwrap_or(end_ms);
            Some(BackgroundVocal {
                begin_ms: bg_begin,
                end_ms: bg_end,
                content: bg_text_parts.concat().trim().to_owned(),
                words: bg_words,
                translation: bg_translation,
                transliteration: std::mem::take(&mut bg_transliteration),
                transliteration_text: bg_transliteration_text,
                keep_parenthesis: false,
            })
        } else {
            None
        };

        let align_right = agent == "v2" || agent == "v4";

        lines.push(LyricLine {
            begin_ms,
            end_ms,
            key: format!("L{}", idx + 1),
            agent,
            align_right,
            part_type,
            content,
            words: fg_words,
            bg,
            translation,
            transliteration,
            transliteration_text,
        });
    }

    if has_any_syllabus && timing != LyricsTiming::Word {
        timing = LyricsTiming::Word;
    }

    finalize_parsed(
        ParsedLyrics {
            timing,
            lang,
            duration_ms: max_end_ms,
            songwriters,
            is_translation_automatically_created: None,
            is_transliteration_automatically_created: None,
            has_translations,
            has_transliterations,
            agents,
            agent_types,
            lyric_offset_ms: 0,
            leading_silence_ms: None,
            source_name,
            source_url,
            curator_name: None,
            curator_url: None,
            verses: Vec::new(),
            lines,
        },
        opts,
    )
}

fn parse_lrc_timestamp_ms(mins_s: &str, secs_s: &str, frac_s: &str, offset_ms: i64) -> Option<u64> {
    let mins: i64 = mins_s.parse().ok()?;
    let secs: i64 = secs_s.parse().ok()?;
    let frac_ms: i64 = if frac_s.len() == 2 {
        frac_s.parse::<i64>().ok()? * 10
    } else {
        frac_s.parse::<i64>().ok()?
    };
    let total = mins * 60_000 + secs * 1_000 + frac_ms - offset_ms;
    Some(total.max(0) as u64)
}

#[derive(Clone)]
struct RawLrcSyllable {
    text: String,
    time: Option<u64>,
    duration: u64,
}

struct RawLrcEntry {
    time: u64,
    text: String,
    syllabus: Vec<RawLrcSyllable>,
    trailing_end_ms: Option<u64>,
    speaker: Option<String>,
}

pub fn parse_lrc_text(lrc: &str, opts: &ParseOptions) -> Option<ParsedLyrics> {
    static TIME_TAG_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static WORD_TAG_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static OFFSET_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static SPEAKER_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static METADATA_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();

    let time_re = TIME_TAG_RE.get_or_init(|| {
        Regex::new(r"\[(\d{1,3}):(\d{2})[.:](\d{2,3})\]").expect("valid LRC time regex")
    });
    let word_re = WORD_TAG_RE.get_or_init(|| {
        Regex::new(r"<(\d{1,3}):(\d{2})[.:](\d{2,3})>").expect("valid ELRC word regex")
    });
    let offset_re = OFFSET_RE.get_or_init(|| {
        Regex::new(r"(?i)\[offset:\s*([+-]?\d+)\s*\]").expect("valid LRC offset regex")
    });
    let speaker_re = SPEAKER_RE.get_or_init(|| {
        Regex::new(r"(?i)^(v\d+|bg|\[\s*(?:v\d+|bg)\s*\]):\s*").expect("valid LRC speaker regex")
    });
    let metadata_re = METADATA_RE.get_or_init(|| {
        Regex::new(r"(?i)^\[(ti|ar|al|by|re|ve|au|length):(.*)\]$")
            .expect("valid LRC metadata regex")
    });

    // First pass: find [offset:...] tag (positive offset shifts lyrics earlier).
    let mut offset_ms: i64 = 0;
    for raw_line in lrc.lines() {
        if let Some(caps) = offset_re.captures(raw_line)
            && let Ok(parsed_offset) = caps[1].parse::<i64>()
        {
            offset_ms = parsed_offset;
            break;
        }
    }

    let mut raw_entries: Vec<RawLrcEntry> = Vec::new();
    let mut current_speaker: Option<String> = None;
    let mut is_enhanced = false;

    for raw_line in lrc.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || metadata_re.is_match(trimmed) || offset_re.is_match(trimmed) {
            continue;
        }

        let line_times: Vec<u64> = time_re
            .captures_iter(trimmed)
            .filter_map(|caps| parse_lrc_timestamp_ms(&caps[1], &caps[2], &caps[3], offset_ms))
            .collect();
        if line_times.is_empty() {
            continue;
        }

        let mut content = time_re.replace_all(trimmed, "").trim().to_owned();

        // Speaker / Walaoke tags (e.g. `v1:`, `v2:`, `bg:`, `[v1]:`, `[bg]:`).
        if let Some(caps) = speaker_re.captures(&content) {
            let tag: String = caps[1]
                .chars()
                .filter(|c| !matches!(c, '[' | ']') && !c.is_whitespace())
                .collect::<String>()
                .to_ascii_lowercase();
            if !tag.is_empty() {
                current_speaker = Some(tag);
            }
            content = speaker_re.replace(&content, "").trim().to_owned();
        }

        // Enhanced LRC word/syllable timestamps (`<mm:ss.xx>` / `<mm:ss.xxx>`).
        let mut parsed_syllabus: Vec<RawLrcSyllable> = Vec::new();
        let mut trailing_end_ms: Option<u64> = None;
        if word_re.is_match(&content) {
            is_enhanced = true;
            let mut last_idx = 0usize;
            let mut current_word_time: Option<u64> = None;

            for caps in word_re.captures_iter(&content) {
                let m = caps.get(0).expect("full match exists");
                if m.start() > last_idx {
                    let seg = &content[last_idx..m.start()];
                    if !seg.is_empty() {
                        parsed_syllabus.push(RawLrcSyllable {
                            text: seg.to_owned(),
                            time: current_word_time,
                            duration: 0,
                        });
                    }
                }
                current_word_time = parse_lrc_timestamp_ms(&caps[1], &caps[2], &caps[3], offset_ms);
                last_idx = m.end();
            }

            if last_idx < content.len() {
                let tail = &content[last_idx..];
                if !tail.is_empty() {
                    parsed_syllabus.push(RawLrcSyllable {
                        text: tail.to_owned(),
                        time: current_word_time,
                        duration: 0,
                    });
                }
            } else if current_word_time.is_some() {
                trailing_end_ms = current_word_time;
            }

            content = word_re.replace_all(&content, "").trim().to_owned();
        }

        // Emit one entry per line timestamp (Compressed LRC support).
        for line_time in line_times {
            let mut line_syllabus = parsed_syllabus.clone();
            if let Some(first) = line_syllabus.first_mut()
                && first.time.is_none()
            {
                first.time = Some(line_time);
            }
            for i in 0..line_syllabus.len().saturating_sub(1) {
                let t0 = line_syllabus[i].time.unwrap_or(line_time);
                let t1 = line_syllabus[i + 1].time.unwrap_or(t0);
                if t1 > t0 {
                    line_syllabus[i].duration = t1 - t0;
                }
            }
            raw_entries.push(RawLrcEntry {
                time: line_time,
                text: content.clone(),
                syllabus: line_syllabus,
                trailing_end_ms,
                speaker: current_speaker.clone(),
            });
        }
    }

    if raw_entries.is_empty() {
        return None;
    }

    raw_entries.sort_by_key(|e| e.time);

    let mut agents: Vec<String> = Vec::new();
    let mut agent_types: HashMap<String, String> = HashMap::new();
    let mut lines = Vec::new();

    for i in 0..raw_entries.len() {
        let begin_ms = raw_entries[i].time;
        let next_time = raw_entries.get(i + 1).map(|e| e.time);
        let text = &raw_entries[i].text;
        if is_musical_filler(text) {
            continue;
        }

        let line_duration = match next_time {
            Some(nt) => nt.saturating_sub(begin_ms),
            None => 5_000,
        };
        let end_ms = match next_time {
            Some(nt) => nt.max(begin_ms + 100),
            None => begin_ms + 5_000,
        };

        let mut words: Vec<LyricWord> = Vec::new();
        if !raw_entries[i].syllabus.is_empty() {
            let mut syls = raw_entries[i].syllabus.clone();
            if let Some(last) = syls.last_mut()
                && last.duration == 0
            {
                let last_time = last.time.unwrap_or(begin_ms);
                let est_end = raw_entries[i]
                    .trailing_end_ms
                    .filter(|&te| te > last_time)
                    .unwrap_or_else(|| begin_ms.saturating_add(line_duration));
                last.duration = est_end.saturating_sub(last_time);
            }
            for syl in syls {
                let leading_ws = syl.text.starts_with(char::is_whitespace);
                let trailing_ws = syl.text.ends_with(char::is_whitespace);
                let trimmed = syl.text.trim();
                if trimmed.is_empty() {
                    if (leading_ws || trailing_ws)
                        && let Some(prev) = words.last_mut()
                    {
                        prev.has_trailing_whitespace = true;
                    }
                    continue;
                }
                if leading_ws && let Some(prev) = words.last_mut() {
                    prev.has_trailing_whitespace = true;
                }
                let s_begin = syl.time.unwrap_or(begin_ms);
                let s_end = s_begin.saturating_add(syl.duration.max(1));
                words.push(LyricWord {
                    begin_ms: s_begin,
                    end_ms: s_end,
                    part_type: "word".to_owned(),
                    content: trimmed.to_owned(),
                    has_trailing_whitespace: trailing_ws,
                });
            }
        } else if is_enhanced {
            words.push(LyricWord {
                begin_ms,
                end_ms,
                part_type: "word".to_owned(),
                content: text.clone(),
                has_trailing_whitespace: false,
            });
        }

        let agent = raw_entries[i].speaker.clone().unwrap_or_default();
        if !agent.is_empty() && !agents.contains(&agent) {
            agents.push(agent.clone());
            let kind = if agent == "bg" { "other" } else { "person" };
            agent_types.insert(agent.clone(), kind.to_owned());
        }
        let align_right = agent == "v2" || agent == "v4";

        let idx = lines.len() + 1;
        lines.push(LyricLine {
            begin_ms,
            end_ms,
            key: format!("L{idx}"),
            agent,
            align_right,
            part_type: String::new(),
            content: text.clone(),
            words,
            bg: None,
            translation: None,
            transliteration: Vec::new(),
            transliteration_text: None,
        });
    }

    let duration_ms = lines.last().map(|l| l.end_ms).unwrap_or(0);
    finalize_parsed(
        ParsedLyrics {
            timing: if is_enhanced {
                LyricsTiming::Word
            } else {
                LyricsTiming::Line
            },
            duration_ms,
            agents,
            agent_types,
            lines,
            ..Default::default()
        },
        opts,
    )
}

pub fn parse_plain_text(text: &str, opts: &ParseOptions) -> Option<ParsedLyrics> {
    let mut lines = Vec::new();
    for raw_line in text.lines() {
        let t = raw_line.trim();
        if is_musical_filler(t) {
            continue;
        }
        let idx = lines.len() + 1;
        lines.push(LyricLine {
            begin_ms: 0,
            end_ms: 0,
            key: format!("L{idx}"),
            agent: String::new(),
            align_right: false,
            part_type: String::new(),
            content: t.to_owned(),
            words: Vec::new(),
            bg: None,
            translation: None,
            transliteration: Vec::new(),
            transliteration_text: None,
        });
    }

    finalize_parsed(
        ParsedLyrics {
            timing: LyricsTiming::None,
            lines,
            ..Default::default()
        },
        opts,
    )
}

/// Lyrics typed or pasted by the user (e.g. iTunes / Cloud Library custom lyrics).
/// Auto-detects Apple TTML XML, KPoe v1/v2 JSON, Unison/LRCLIB JSON, Enhanced/Compressed/Standard LRC,
/// and falls back to plain text.
pub fn parse_user_text(text: &str, opts: &ParseOptions) -> Option<ParsedLyrics> {
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.starts_with('<')
        && let Ok(parsed) = parse_lyrics_with_options(trimmed, opts)
        && !parsed.lines.is_empty()
    {
        return Some(parsed);
    }

    if trimmed.starts_with('{')
        && let Some(parsed) = parse_kpoe_json(trimmed, opts)
            .or_else(|| parse_unison_json(trimmed, None, opts))
            .or_else(|| parse_lrclib_json(trimmed, opts))
    {
        return Some(parsed);
    }

    parse_lrc_text(trimmed, opts).or_else(|| parse_plain_text(trimmed, opts))
}

pub fn parse_lrclib_json(json_str: &str, opts: &ParseOptions) -> Option<ParsedLyrics> {
    let root: Value = serde_json::from_str(json_str).ok()?;
    let track_id = root.get("id").and_then(Value::as_u64);

    let mut parsed = if let Some(synced) = root.get("syncedLyrics").and_then(Value::as_str) {
        parse_lrc_text(synced, opts)
    } else {
        None
    };

    if parsed.is_none()
        && let Some(plain) = root.get("plainLyrics").and_then(Value::as_str)
    {
        parsed = parse_plain_text(plain, opts);
    }

    let mut parsed = parsed?;
    parsed.source_name = Some("LRCLIB".to_owned());
    parsed.source_url = Some(match track_id {
        Some(id) => format!("https://lrclib.net/tracks/{id}"),
        None => "https://lrclib.net/".to_owned(),
    });
    Some(parsed)
}

pub fn parse_unison_json(
    json_str: &str,
    fallback_video_id: Option<&str>,
    opts: &ParseOptions,
) -> Option<ParsedLyrics> {
    let root: Value = serde_json::from_str(json_str).ok()?;
    if !root
        .get("success")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }
    let data = root.get("data")?;
    let raw_lyrics = data.get("lyrics").and_then(Value::as_str)?;
    let format = data
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();

    let mut parsed = match format.as_str() {
        "ttml" => parse_lyrics_with_options(raw_lyrics, opts).ok()?,
        "lrc" | "elrc" | "enhanced_lrc" => parse_lrc_text(raw_lyrics, opts)?,
        _ => parse_plain_text(raw_lyrics, opts)?,
    };

    if parsed.lang.is_empty()
        && let Some(lang) = data.get("language").and_then(Value::as_str)
    {
        parsed.lang = lang.to_owned();
    }

    let video_id = data
        .get("videoId")
        .and_then(Value::as_str)
        .or(fallback_video_id);
    let unison_id = data.get("id").and_then(Value::as_str);

    let source_url = match (video_id, unison_id) {
        (Some(vid), Some(uid)) => {
            format!("https://unison.betterlyrics.org/song/{vid}?variantId={uid}")
        }
        (Some(vid), None) => format!("https://unison.betterlyrics.org/song/{vid}"),
        (None, Some(uid)) => format!("https://unison.betterlyrics.org/song/?variantId={uid}"),
        (None, None) => "https://unison.betterlyrics.org/".to_owned(),
    };

    let submitter = data.get("submitter");
    let curator_name = submitter
        .and_then(|s| {
            if let Some(name) = s.as_str() {
                Some(name.trim().to_owned())
            } else {
                s.get("displayName")
                    .or_else(|| s.get("name"))
                    .and_then(Value::as_str)
                    .map(|n| n.trim().to_owned())
            }
        })
        .filter(|s| !s.is_empty());

    let curator_url = submitter
        .and_then(|s| s.get("keyId").and_then(Value::as_str))
        .filter(|k| !k.is_empty())
        .map(|k| format!("https://unison.betterlyrics.org/curator/{k}"));

    parsed.source_name = Some("Unison".to_owned());
    parsed.source_url = Some(source_url);
    parsed.curator_name = curator_name;
    parsed.curator_url = curator_url;

    Some(parsed)
}

pub fn score_lyrics(parsed: &ParsedLyrics) -> u32 {
    if parsed.lines.is_empty() {
        return 0;
    }

    let has_syllables = parsed.lines.iter().any(|l| !l.words.is_empty());
    let base: u32 = if parsed.timing == LyricsTiming::Word || has_syllables {
        3000
    } else if parsed.timing == LyricsTiming::Line {
        2000
    } else {
        1000
    };

    let mut rich: u32 = 0;
    if !parsed.agent_types.is_empty() {
        rich += 100 + (parsed.agent_types.len().min(5) as u32) * 10;
    } else if parsed.lines.iter().any(|l| !l.agent.is_empty()) {
        rich += 60;
    }

    if parsed.verses.iter().any(|v| !v.part_type.trim().is_empty()) {
        rich += 80;
    } else if parsed.lines.iter().any(|l| !l.part_type.is_empty()) {
        rich += 40;
    }
    if parsed.lines.iter().any(|l| l.bg.is_some()) {
        rich += 40;
    }
    if parsed.has_transliterations
        || parsed
            .lines
            .iter()
            .any(|l| l.transliteration_text.is_some() || !l.transliteration.is_empty())
    {
        rich += 30;
    }
    if parsed.has_translations || parsed.lines.iter().any(|l| l.translation.is_some()) {
        rich += 20;
    }
    if !parsed.songwriters.is_empty() {
        rich += 10;
    }

    base + rich
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_kpoe_word_synced_payload() {
        let json = r#"{
            "type": "Word",
            "metadata": {
                "source": "Apple Music",
                "songWriters": ["Max Martin", "The Weeknd"],
                "agents": { "v1": { "type": "person" } },
                "language": "en"
            },
            "lyrics": [
                {
                    "time": 1000,
                    "duration": 2000,
                    "text": "Hello world",
                    "element": { "singer": "v1", "songPart": "Verse" },
                    "syllabus": [
                        { "time": 1000, "duration": 900, "text": "Hello ", "isBackground": false },
                        { "time": 2000, "duration": 1000, "text": "world", "isBackground": false }
                    ],
                    "translation": "Hola mundo"
                }
            ]
        }"#;
        let parsed = parse_kpoe_json(json, &ParseOptions::default()).unwrap();
        assert_eq!(parsed.timing, LyricsTiming::Word);
        assert_eq!(parsed.songwriters, vec!["Max Martin", "The Weeknd"]);
        assert_eq!(parsed.source_name.as_deref(), Some("Apple Music"));
        assert_eq!(parsed.lines.len(), 1);
        assert_eq!(parsed.lines[0].words.len(), 2);
        assert_eq!(parsed.lines[0].words[0].content, "Hello");
        assert!(parsed.lines[0].words[0].has_trailing_whitespace);
        assert_eq!(parsed.lines[0].translation.as_deref(), Some("Hola mundo"));
        assert!(score_lyrics(&parsed) >= 3100);
    }

    #[test]
    fn parses_lrclib_synced_and_plain() {
        let json = r#"{
            "id": 42,
            "syncedLyrics": "[00:10.50] First line\n[00:15.000] Second line\n[00:18.00] ♪"
        }"#;
        let parsed = parse_lrclib_json(json, &ParseOptions::default()).unwrap();
        assert_eq!(parsed.timing, LyricsTiming::Line);
        assert_eq!(parsed.lines.len(), 2);
        assert_eq!(parsed.lines[0].begin_ms, 10_500);
        assert_eq!(parsed.lines[0].end_ms, 15_000);
        assert_eq!(parsed.source_name.as_deref(), Some("LRCLIB"));
        assert_eq!(
            parsed.source_url.as_deref(),
            Some("https://lrclib.net/tracks/42")
        );
    }

    #[test]
    fn parses_unison_lrc_with_submitter() {
        let json = r#"{
            "success": true,
            "data": {
                "id": "u1",
                "format": "lrc",
                "syncType": "linesync",
                "lyrics": "[00:05.00] Line one\n[00:10.00] Line two",
                "submitter": { "displayName": "Ibra", "keyId": "k99" }
            }
        }"#;
        let parsed = parse_unison_json(json, Some("vid123"), &ParseOptions::default()).unwrap();
        assert_eq!(parsed.timing, LyricsTiming::Line);
        assert_eq!(parsed.source_name.as_deref(), Some("Unison"));
        assert_eq!(parsed.curator_name.as_deref(), Some("Ibra"));
        assert_eq!(
            parsed.curator_url.as_deref(),
            Some("https://unison.betterlyrics.org/curator/k99")
        );
    }

    #[test]
    fn parses_enhanced_lrc_with_offset_speakers_and_compressed_timestamps() {
        let lrc = "\
[ti:Test Song]
[ar:Tester]
[offset:500]
[00:10.50][00:20.50]v1: <00:10.50>Hel<00:10.75>lo <00:11.00>world<00:11.80>
[00:15.50]v2: Reply line
[00:18.50][bg]: Echo line
";
        let parsed = parse_user_text(lrc, &ParseOptions::default()).unwrap();
        assert_eq!(parsed.timing, LyricsTiming::Word);
        assert_eq!(parsed.lines.len(), 4);

        // Compressed LRC sorted by time: 10.0s, 15.0s, 18.0s, 20.0s (shifted by -500ms offset)
        assert_eq!(parsed.lines[0].begin_ms, 10_000);
        assert_eq!(parsed.lines[0].agent, "v1");
        assert!(!parsed.lines[0].align_right);
        assert_eq!(parsed.lines[0].content, "Hello world");
        assert_eq!(parsed.lines[0].words.len(), 3);
        assert_eq!(parsed.lines[0].words[0].content, "Hel");
        assert!(!parsed.lines[0].words[0].has_trailing_whitespace);
        assert_eq!(parsed.lines[0].words[0].begin_ms, 10_000);
        assert_eq!(parsed.lines[0].words[0].end_ms, 10_250);
        assert_eq!(parsed.lines[0].words[1].content, "lo");
        assert!(parsed.lines[0].words[1].has_trailing_whitespace);
        assert_eq!(parsed.lines[0].words[2].content, "world");
        assert_eq!(parsed.lines[0].words[2].end_ms, 11_300);

        // Second line: v2 right-aligned, wrapped into single word because is_enhanced
        assert_eq!(parsed.lines[1].begin_ms, 15_000);
        assert_eq!(parsed.lines[1].agent, "v2");
        assert!(parsed.lines[1].align_right);
        assert_eq!(parsed.lines[1].words.len(), 1);

        // Third line: [bg]: speaker tag
        assert_eq!(parsed.lines[2].begin_ms, 18_000);
        assert_eq!(parsed.lines[2].agent, "bg");
        assert_eq!(parsed.lines[2].content, "Echo line");

        // Fourth line: second timestamp from compressed LRC
        assert_eq!(parsed.lines[3].begin_ms, 20_000);
        assert_eq!(parsed.lines[3].content, "Hello world");
    }

    #[test]
    fn parses_kpoe_v1_syllable_format_via_user_text() {
        let json = r#"{
            "type": "syllable",
            "metadata": { "source": "KPoe", "language": "en" },
            "lyrics": [
                {
                    "time": 1000,
                    "duration": 500,
                    "text": "Good ",
                    "isLineEnding": 0,
                    "element": { "singer": "v1", "songPart": "Verse" }
                },
                {
                    "time": 1500,
                    "duration": 600,
                    "text": "day",
                    "isLineEnding": 1,
                    "element": { "singer": "v1", "songPart": "Verse" }
                },
                {
                    "time": 2500,
                    "duration": 700,
                    "text": "ooh",
                    "isLineEnding": 1,
                    "element": { "singer": "v1", "songPart": "Verse", "isBackground": true }
                }
            ]
        }"#;
        let parsed = parse_user_text(json, &ParseOptions::default()).unwrap();
        assert_eq!(parsed.timing, LyricsTiming::Word);
        assert_eq!(parsed.lines.len(), 2);
        assert_eq!(parsed.lines[0].content, "Good day");
        assert_eq!(parsed.lines[0].begin_ms, 1000);
        assert_eq!(parsed.lines[0].end_ms, 2100);
        assert_eq!(parsed.lines[0].words.len(), 2);
        assert_eq!(parsed.lines[0].words[0].content, "Good");
        assert!(parsed.lines[0].words[0].has_trailing_whitespace);
        assert_eq!(parsed.lines[1].bg.as_ref().unwrap().content, "ooh");
    }

    #[test]
    fn parse_user_text_auto_detects_ttml_and_plain() {
        let ttml = r#"<?xml version="1.0" encoding="UTF-8"?>
<tt xmlns="http://www.w3.org/ns/ttml" xmlns:itunes="http://music.apple.com/lyric-ttml-internal" itunes:timing="Word">
  <body>
    <div begin="1.0" end="4.0">
      <p begin="1.0" end="3.0"><span begin="1.0" end="2.0">Apple</span> <span begin="2.0" end="3.0">TTML</span></p>
    </div>
  </body>
</tt>"#;
        let parsed_ttml = parse_user_text(ttml, &ParseOptions::default()).unwrap();
        assert_eq!(parsed_ttml.timing, LyricsTiming::Word);
        assert_eq!(parsed_ttml.lines.len(), 1);
        assert_eq!(parsed_ttml.lines[0].content, "Apple TTML");
        assert_eq!(parsed_ttml.lines[0].words.len(), 2);

        let plain = "First plain line\nSecond plain line";
        let parsed_plain = parse_user_text(plain, &ParseOptions::default()).unwrap();
        assert_eq!(parsed_plain.timing, LyricsTiming::None);
        assert_eq!(parsed_plain.lines.len(), 2);
    }
}
