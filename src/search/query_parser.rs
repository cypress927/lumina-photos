use crate::storage::db::FilterCriteria;
use chrono::{Datelike, Duration, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedChip {
    pub kind: String, // "date" | "location" | "person" | "exclude_person" | "camera" | "lens" | "type" | "orient" | "tag" | "favorite" | "ocr" | "exclude" | "semantic"
    pub label: String,
    pub raw: String,
}

#[derive(Debug, Clone)]
pub struct ParsedQuery {
    pub semantic_text: String,
    pub fulltext_text: String,
    pub ocr_only_text: Option<String>,
    pub exclude_terms: Vec<String>,
    pub filter: FilterCriteria,
    pub chips: Vec<ParsedChip>,
}

/// Parses Chinese + English natural language queries and structured search operators.
/// Examples:
///   "去年夏天在东京拍的拉面" -> date(last summer) + loc(东京) + semantic(拉面)
///   "2024年5月 收藏 横图 camera:sony -截图" -> date + fav + landscape + camera + exclude
pub fn parse_query(
    raw_input: &str,
    known_people: &[(i64, String)],
    known_places: &[String],
) -> ParsedQuery {
    let original = raw_input.trim().to_string();
    let mut filter = FilterCriteria::default();
    let mut chips = Vec::new();
    let mut exclude_terms = Vec::new();
    let mut ocr_terms = Vec::new();
    let mut free_tokens: Vec<String> = Vec::new();

    // 1. Tokenize respecting quotes, process structured `key:value` and `-exclude` tokens first
    for tok in split_respecting_quotes(&original) {
        if tok.is_empty() {
            continue;
        }
        let is_neg = tok.starts_with('-') && tok.len() > 1;
        let body = if is_neg { &tok[1..] } else { tok.as_str() };

        if let Some((k, v)) = body.split_once(':') {
            let key = k.to_lowercase();
            let val = v.trim_matches('"').trim();
            if val.is_empty() {
                continue;
            }
            match key.as_str() {
                "person" | "p" | "人" | "人物" => {
                    if let Some((pid, pname)) = known_people
                        .iter()
                        .find(|(_, n)| n.eq_ignore_ascii_case(val) || n.contains(val))
                    {
                        if is_neg {
                            filter.exclude_person_ids.push(*pid);
                            chips.push(ParsedChip {
                                kind: "exclude_person".into(),
                                label: format!("不含人物: {pname}"),
                                raw: tok.clone(),
                            });
                        } else {
                            filter.person_ids.push(*pid);
                            chips.push(ParsedChip {
                                kind: "person".into(),
                                label: format!("人物: {pname}"),
                                raw: tok.clone(),
                            });
                        }
                    } else if !is_neg {
                        free_tokens.push(val.to_string());
                    }
                    continue;
                }
                "loc" | "location" | "place" | "地点" => {
                    filter.location_like = Some(val.to_string());
                    chips.push(ParsedChip {
                        kind: "location".into(),
                        label: format!("地点: {val}"),
                        raw: tok.clone(),
                    });
                    continue;
                }
                "tag" | "t" | "标签" => {
                    if is_neg {
                        filter.exclude_tags.push(val.to_string());
                        chips.push(ParsedChip {
                            kind: "exclude".into(),
                            label: format!("排除标签: {val}"),
                            raw: tok.clone(),
                        });
                    } else {
                        filter.tag_names.push(val.to_string());
                        chips.push(ParsedChip {
                            kind: "tag".into(),
                            label: format!("标签: {val}"),
                            raw: tok.clone(),
                        });
                    }
                    continue;
                }
                "cam" | "camera" | "相机" | "设备" => {
                    filter.camera_like = Some(val.to_string());
                    chips.push(ParsedChip {
                        kind: "camera".into(),
                        label: format!("设备: {val}"),
                        raw: tok.clone(),
                    });
                    continue;
                }
                "lens" | "镜头" => {
                    filter.lens_like = Some(val.to_string());
                    chips.push(ParsedChip {
                        kind: "lens".into(),
                        label: format!("镜头: {val}"),
                        raw: tok.clone(),
                    });
                    continue;
                }
                "type" | "media" | "格式" | "类型" => {
                    let norm = match val.to_lowercase().as_str() {
                        "video" | "vid" | "mp4" | "mov" | "视频" => Some("video"),
                        "raw" | "dng" | "arw" | "cr3" | "nef" => Some("raw"),
                        "live" | "动图" => Some("live"),
                        "photo" | "image" | "jpg" | "jpeg" | "png" | "照片" => Some("photo"),
                        _ => None,
                    };
                    if let Some(mt) = norm {
                        filter.media_type = Some(mt.to_string());
                        chips.push(ParsedChip {
                            kind: "type".into(),
                            label: format!("类型: {mt}"),
                            raw: tok.clone(),
                        });
                        continue;
                    }
                }
                "orient" | "orientation" | "方向" => {
                    let norm = match val.to_lowercase().as_str() {
                        "landscape" | "h" | "横" | "横图" => Some(("landscape", "横图")),
                        "portrait" | "v" | "竖" | "竖图" => Some(("portrait", "竖图")),
                        "square" | "sq" | "方" | "方图" => Some(("square", "方图")),
                        _ => None,
                    };
                    if let Some((o, lbl)) = norm {
                        filter.orientation = Some(o.to_string());
                        chips.push(ParsedChip {
                            kind: "orient".into(),
                            label: lbl.to_string(),
                            raw: tok.clone(),
                        });
                        continue;
                    }
                }
                "is" => {
                    if matches!(val.to_lowercase().as_str(), "fav" | "favorite" | "star" | "收藏") {
                        filter.favorite_only = true;
                        chips.push(ParsedChip {
                            kind: "favorite".into(),
                            label: "已收藏".into(),
                            raw: tok.clone(),
                        });
                        continue;
                    }
                }
                "after" | "from" | "since" => {
                    if let Some(ms) = parse_date_start_ms(val) {
                        filter.date_from_ms = Some(ms);
                        chips.push(ParsedChip {
                            kind: "date".into(),
                            label: format!("晚于 {val}"),
                            raw: tok.clone(),
                        });
                        continue;
                    }
                }
                "before" | "until" | "to" => {
                    if let Some(ms) = parse_date_end_ms(val) {
                        filter.date_to_ms = Some(ms);
                        chips.push(ParsedChip {
                            kind: "date".into(),
                            label: format!("早于 {val}"),
                            raw: tok.clone(),
                        });
                        continue;
                    }
                }
                "year" | "年" => {
                    if let Ok(y) = val.parse::<i32>() {
                        if let Some((s, e)) = year_bounds_ms(y) {
                            filter.date_from_ms = Some(s);
                            filter.date_to_ms = Some(e);
                            chips.push(ParsedChip {
                                kind: "date".into(),
                                label: format!("{y}年"),
                                raw: tok.clone(),
                            });
                            continue;
                        }
                    }
                }
                "ocr" | "text" | "文字" => {
                    ocr_terms.push(val.to_string());
                    chips.push(ParsedChip {
                        kind: "ocr".into(),
                        label: format!("图内文字: {val}"),
                        raw: tok.clone(),
                    });
                    continue;
                }
                _ => {}
            }
        }

        if is_neg {
            exclude_terms.push(body.trim_matches('"').to_string());
            chips.push(ParsedChip {
                kind: "exclude".into(),
                label: format!("排除: {body}"),
                raw: tok.clone(),
            });
            continue;
        }

        free_tokens.push(tok);
    }

    // 2. Natural-language extraction over free text (Chinese & English)
    let mut remainder = free_tokens.join(" ");

    // 2a. Explicit YYYY年MM月 / YYYY-MM / YYYY年
    if filter.date_from_ms.is_none() && filter.date_to_ms.is_none() {
        if let Some((matched, label, s, e)) = extract_chinese_or_iso_date(&remainder) {
            filter.date_from_ms = Some(s);
            filter.date_to_ms = Some(e);
            chips.push(ParsedChip {
                kind: "date".into(),
                label,
                raw: matched.clone(),
            });
            remainder = remainder.replace(&matched, " ");
        }
    }

    // 2b. Relative time + Season extraction (e.g. "去年夏天", "今年冬天", "最近30天", "上个月")
    if filter.date_from_ms.is_none() && filter.date_to_ms.is_none() {
        if let Some((matched, label, s, e)) = extract_relative_date(&remainder) {
            filter.date_from_ms = Some(s);
            filter.date_to_ms = Some(e);
            chips.push(ParsedChip {
                kind: "date".into(),
                label,
                raw: matched.clone(),
            });
            remainder = remainder.replace(&matched, " ");
        }
    }

    // 2c. Natural language media/orientation/favorite hints
    let nl_flags: &[(&str, &str, &str)] = &[
        ("收藏", "fav", "已收藏"),
        ("最爱", "fav", "已收藏"),
        ("视频", "video", "类型: 视频"),
        ("录像", "video", "类型: 视频"),
        ("横图", "landscape", "横图"),
        ("横拍", "landscape", "横图"),
        ("竖图", "portrait", "竖图"),
        ("竖拍", "portrait", "竖图"),
        ("方图", "square", "方图"),
    ];
    for &(kw, code, lbl) in nl_flags {
        if remainder.contains(kw) {
            match code {
                "fav" if !filter.favorite_only => {
                    filter.favorite_only = true;
                    chips.push(ParsedChip {
                        kind: "favorite".into(),
                        label: lbl.into(),
                        raw: kw.into(),
                    });
                    remainder = remainder.replace(kw, " ");
                }
                "video" if filter.media_type.is_none() => {
                    filter.media_type = Some("video".into());
                    chips.push(ParsedChip {
                        kind: "type".into(),
                        label: lbl.into(),
                        raw: kw.into(),
                    });
                    remainder = remainder.replace(kw, " ");
                }
                "landscape" | "portrait" | "square" if filter.orientation.is_none() => {
                    filter.orientation = Some(code.into());
                    chips.push(ParsedChip {
                        kind: "orient".into(),
                        label: lbl.into(),
                        raw: kw.into(),
                    });
                    remainder = remainder.replace(kw, " ");
                }
                _ => {}
            }
        }
    }

    // 2d. Named people match inside natural language (longest names first)
    let mut sorted_people = known_people.to_vec();
    sorted_people.sort_by(|a, b| b.1.len().cmp(&a.1.len()));
    for (pid, pname) in &sorted_people {
        if pname.chars().count() >= 2 && remainder.contains(pname.as_str()) {
            if !filter.person_ids.contains(pid) {
                filter.person_ids.push(*pid);
                chips.push(ParsedChip {
                    kind: "person".into(),
                    label: format!("人物: {pname}"),
                    raw: pname.clone(),
                });
            }
            remainder = remainder.replace(pname.as_str(), " ");
        }
    }

    // 2e. Known place match inside natural language (only if no explicit loc: set)
    if filter.location_like.is_none() {
        for place in known_places {
            if place.chars().count() >= 2 && remainder.contains(place.as_str()) {
                filter.location_like = Some(place.clone());
                chips.push(ParsedChip {
                    kind: "location".into(),
                    label: format!("地点: {place}"),
                    raw: place.clone(),
                });
                remainder = remainder.replace(place.as_str(), " ");
                break;
            }
        }
    }

    // Clean Chinese natural language glue words from the remaining semantic query
    for filler in [
        "拍摄的照片",
        "拍摄的图片",
        "拍的照片",
        "拍的图片",
        "拍摄的",
        "拍的",
        "里的",
        "中的",
        "照片",
        "图片",
        "在",
    ] {
        remainder = remainder.replace(filler, " ");
    }

    let cleaned_semantic = remainder
        .split_whitespace()
        .filter(|w| *w != "的" && *w != "和" && *w != "与")
        .collect::<Vec<_>>()
        .join(" ");

    let ocr_only_text = if ocr_terms.is_empty() {
        None
    } else {
        Some(ocr_terms.join(" "))
    };

    if !cleaned_semantic.is_empty() {
        chips.push(ParsedChip {
            kind: "semantic".into(),
            label: format!("内容: {cleaned_semantic}"),
            raw: cleaned_semantic.clone(),
        });
    }

    let fulltext_text = if !cleaned_semantic.is_empty() {
        cleaned_semantic.clone()
    } else if let Some(ref o) = ocr_only_text {
        o.clone()
    } else {
        String::new()
    };

    ParsedQuery {
        semantic_text: cleaned_semantic,
        fulltext_text,
        ocr_only_text,
        exclude_terms,
        filter,
        chips,
    }
}

fn split_respecting_quotes(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in s.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                cur.push(ch);
            }
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn year_bounds_ms(year: i32) -> Option<(i64, i64)> {
    let s = NaiveDate::from_ymd_opt(year, 1, 1)?.and_hms_opt(0, 0, 0)?;
    let e = NaiveDate::from_ymd_opt(year, 12, 31)?.and_hms_opt(23, 59, 59)?;
    Some((
        Utc.from_utc_datetime(&s).timestamp_millis(),
        Utc.from_utc_datetime(&e).timestamp_millis() + 999,
    ))
}

fn month_bounds_ms(year: i32, month: u32) -> Option<(i64, i64)> {
    let s = NaiveDate::from_ymd_opt(year, month, 1)?.and_hms_opt(0, 0, 0)?;
    let next_m = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)?
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)?
    };
    let e_ms = Utc
        .from_utc_datetime(&next_m.and_hms_opt(0, 0, 0)?)
        .timestamp_millis()
        - 1;
    Some((Utc.from_utc_datetime(&s).timestamp_millis(), e_ms))
}

fn parse_date_start_ms(s: &str) -> Option<i64> {
    let parts: Vec<u32> = s.split('-').filter_map(|p| p.parse().ok()).collect();
    match parts.as_slice() {
        [y] => year_bounds_ms(*y as i32).map(|x| x.0),
        [y, m] => month_bounds_ms(*y as i32, *m).map(|x| x.0),
        [y, m, d] => {
            let dt = NaiveDate::from_ymd_opt(*y as i32, *m, *d)?.and_hms_opt(0, 0, 0)?;
            Some(Utc.from_utc_datetime(&dt).timestamp_millis())
        }
        _ => None,
    }
}

fn parse_date_end_ms(s: &str) -> Option<i64> {
    let parts: Vec<u32> = s.split('-').filter_map(|p| p.parse().ok()).collect();
    match parts.as_slice() {
        [y] => year_bounds_ms(*y as i32).map(|x| x.1),
        [y, m] => month_bounds_ms(*y as i32, *m).map(|x| x.1),
        [y, m, d] => {
            let dt = NaiveDate::from_ymd_opt(*y as i32, *m, *d)?.and_hms_opt(23, 59, 59)?;
            Some(Utc.from_utc_datetime(&dt).timestamp_millis() + 999)
        }
        _ => None,
    }
}

fn extract_chinese_or_iso_date(text: &str) -> Option<(String, String, i64, i64)> {
    // Match `YYYY年M月` or `YYYY年`
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    for i in 0..n {
        if i + 4 <= n
            && chars[i..i + 4].iter().all(|c| c.is_ascii_digit())
            && (i == 0 || !chars[i - 1].is_ascii_digit())
        {
            let y_str: String = chars[i..i + 4].iter().collect();
            let Ok(year) = y_str.parse::<i32>() else {
                continue;
            };
            if !(1970..=2100).contains(&year) {
                continue;
            }
            if i + 4 < n && (chars[i + 4] == '年' || chars[i + 4] == '-') {
                let sep = chars[i + 4];
                // Check for month right after
                let mut m_end = i + 5;
                while m_end < n && m_end < i + 7 && chars[m_end].is_ascii_digit() {
                    m_end += 1;
                }
                if m_end > i + 5 {
                    let m_str: String = chars[i + 5..m_end].iter().collect();
                    if let Ok(month) = m_str.parse::<u32>() {
                        if (1..=12).contains(&month) {
                            let has_yue = m_end < n && chars[m_end] == '月';
                            let end_idx = if has_yue { m_end + 1 } else { m_end };
                            if sep == '年' || has_yue || sep == '-' {
                                if let Some((s, e)) = month_bounds_ms(year, month) {
                                    let matched: String = chars[i..end_idx].iter().collect();
                                    return Some((matched, format!("{year}年{month}月"), s, e));
                                }
                            }
                        }
                    }
                }
                if sep == '年' {
                    if let Some((s, e)) = year_bounds_ms(year) {
                        let matched: String = chars[i..i + 5].iter().collect();
                        return Some((matched, format!("{year}年"), s, e));
                    }
                }
            }
        }
    }
    None
}

fn season_bounds(year: i32, season: &str) -> Option<(i64, i64)> {
    match season {
        "spring" => Some((month_bounds_ms(year, 3)?.0, month_bounds_ms(year, 5)?.1)),
        "summer" => Some((month_bounds_ms(year, 6)?.0, month_bounds_ms(year, 8)?.1)),
        "autumn" => Some((month_bounds_ms(year, 9)?.0, month_bounds_ms(year, 11)?.1)),
        "winter" => Some((month_bounds_ms(year, 12)?.0, month_bounds_ms(year + 1, 2)?.1)),
        _ => None,
    }
}

fn extract_relative_date(text: &str) -> Option<(String, String, i64, i64)> {
    let now = Utc::now();
    let cur_year = now.year();

    let year_prefixes: &[(&str, i32, &str)] = &[
        ("今年", cur_year, "今年"),
        ("去年", cur_year - 1, "去年"),
        ("前年", cur_year - 2, "前年"),
    ];
    let seasons: &[(&str, &str, &str)] = &[
        ("春天", "spring", "春季"),
        ("春季", "spring", "春季"),
        ("夏天", "summer", "夏季"),
        ("夏季", "summer", "夏季"),
        ("秋天", "autumn", "秋季"),
        ("秋季", "autumn", "秋季"),
        ("冬天", "winter", "冬季"),
        ("冬季", "winter", "冬季"),
    ];

    for &(yp, y, ylbl) in year_prefixes {
        for &(sk, scode, slbl) in seasons {
            let combo = format!("{yp}{sk}");
            if text.contains(&combo) {
                if let Some((s, e)) = season_bounds(y, scode) {
                    return Some((combo, format!("{ylbl}{slbl} ({y})"), s, e));
                }
            }
        }
    }

    for &(yp, y, ylbl) in year_prefixes {
        if text.contains(yp) {
            if let Some((s, e)) = year_bounds_ms(y) {
                return Some((yp.into(), format!("{ylbl} ({y})"), s, e));
            }
        }
    }

    let end_now = now.timestamp_millis();
    if text.contains("今天") {
        let start = Utc
            .from_utc_datetime(&now.date_naive().and_hms_opt(0, 0, 0)?)
            .timestamp_millis();
        return Some(("今天".into(), "今天".into(), start, end_now));
    }
    if text.contains("昨天") {
        let yday = now.date_naive() - Duration::days(1);
        let s = Utc.from_utc_datetime(&yday.and_hms_opt(0, 0, 0)?).timestamp_millis();
        let e = Utc.from_utc_datetime(&yday.and_hms_opt(23, 59, 59)?).timestamp_millis() + 999;
        return Some(("昨天".into(), "昨天".into(), s, e));
    }
    if text.contains("最近7天") || text.contains("最近一周") || text.contains("本周") {
        let matched = if text.contains("最近7天") {
            "最近7天"
        } else if text.contains("最近一周") {
            "最近一周"
        } else {
            "本周"
        };
        let s = (now - Duration::days(7)).timestamp_millis();
        return Some((matched.into(), "最近7天".into(), s, end_now));
    }
    if text.contains("最近30天") || text.contains("最近一个月") {
        let matched = if text.contains("最近30天") {
            "最近30天"
        } else {
            "最近一个月"
        };
        let s = (now - Duration::days(30)).timestamp_millis();
        return Some((matched.into(), "最近30天".into(), s, end_now));
    }
    if text.contains("上个月") {
        let (y, m) = if now.month() == 1 {
            (cur_year - 1, 12)
        } else {
            (cur_year, now.month() - 1)
        };
        if let Some((s, e)) = month_bounds_ms(y, m) {
            return Some(("上个月".into(), format!("上个月 ({y}-{m:02})"), s, e));
        }
    }
    if text.contains("这个月") || text.contains("本月") {
        let matched = if text.contains("这个月") { "这个月" } else { "本月" };
        if let Some((s, e)) = month_bounds_ms(cur_year, now.month()) {
            return Some((matched.into(), format!("本月 ({cur_year}-{:02})", now.month()), s, e));
        }
    }
    None
}
