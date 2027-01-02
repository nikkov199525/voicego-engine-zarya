use zarya_tts::g2p::{self, TargetItem};

#[test]
fn navigation_words_and_tactile_descriptions() {
    assert_eq!(raw_lines("На ощупь"), ["#n^oWYP#"]);
    assert_eq!(raw_lines("Ввод"), ["#vot#"]);
    assert_eq!(raw_lines("ОК"), raw_lines("окей"));
    assert_eq!(raw_lines("щелкните"), raw_lines("щёлкните"));
    assert_eq!(raw_lines("Щелчок"), ["#W$lQOk#"]);
    assert_eq!(raw_lines("Кнопка"), ["#knopk@#"]);
    assert_eq!(raw_lines("Здравствуйте"), ["#zdrastvJjT$#"]);
    assert_eq!(raw_lines("Здравствуй"), ["#zdrastvJj#"]);
    assert!(raw_lines("Выполнение команды")[0].starts_with("#vIp"));
}

fn raw_lines(text: &str) -> Vec<String> {
    let dict = g2p::builtin_dictionary();
    let segs = g2p::text_to_segments(text, &dict);
    let mut lines = Vec::new();
    for seg in segs {
        let mut out = String::new();
        let mut cur: Vec<char> = Vec::new();
        let mut fragments: Vec<String> = Vec::new();
        for item in &seg.items {
            match item {
                TargetItem::Phone(tp) => {
                    if tp.sym != "#" && !tp.sym.is_empty() {
                        if let Some(c) = tp.sym.chars().next() {
                            cur.push(c);
                        }
                    }
                }
                TargetItem::PauseMs(_) => {
                    if !cur.is_empty() {
                        g2p::apply_voicing_chars(&mut cur);
                        fragments.push(format!("#{}#", cur.iter().collect::<String>()));
                        cur.clear();
                    }
                }
            }
        }
        if !cur.is_empty() {
            g2p::apply_voicing_chars(&mut cur);
            fragments.push(format!("#{}#", cur.iter().collect::<String>()));
        }
        out.push_str(&fragments.join("|"));
        if seg.question {
            out.push_str(" ?");
        } else if seg.exclaim {
            out.push_str(" !");
        }
        lines.push(out);
    }
    lines
}

fn raw_one(text: &str) -> String {
    raw_lines(text).into_iter().next().unwrap_or_default()
}

#[test]
fn inflected_forms_keep_their_vowels_and_stress() {
    for (word, marked) in [
        ("показывает", "пока́зывает"),
        ("действительно", "действи́тельно"),
        ("свидания", "свида́ния"),
        ("число", "число́"),
        ("чисел", "чи́сел"),
        ("детьми", "детьми́"),
        ("регулировка", "регулиро́вка"),
    ] {
        assert_eq!(raw_one(word), raw_one(marked), "{word}");
    }
    for text in ["копию", "версию", "приложению", "по умолчанию"] {
        assert!(raw_one(text).ends_with("$Y#"), "{text}");
    }
    assert!(raw_one("приложение").ends_with("N$#"));
}

#[test]
fn interface_forms_retain_the_stressed_vowel_without_pack_hints() {
    for (word, marked) in [
        ("питанию", "пита́нию"),
        ("местоположении", "местоположе́нии"),
        ("подключением", "подключе́нием"),
        ("воспроизведению", "воспроизведе́нию"),
        ("уведомлениями", "уведомле́ниями"),
        ("уведомьте", "уве́домьте"),
        ("копированием", "копи́рованием"),
        ("форматирования", "формати́рования"),
        ("переименованию", "переименова́нию"),
        ("разрешено", "разрешено́"),
    ] {
        assert_eq!(raw_one(word), raw_one(marked), "{word}");
    }
}

#[test]
fn navigation_and_counted_nouns_keep_their_lexical_stress() {
    for (text, spoken) in [
        ("до начала слова", "до нача́ла сло́ва"),
        ("с начала строки", "с нача́ла строки́"),
        ("выделить до конца слова", "выделить до конца сло́ва"),
        ("она начала читать", "она начала́ читать"),
        ("первые слова", "первые слова́"),
        ("начало, слова", "начало, слова́"),
        ("она начала́", "она начала"),
        ("2 слова", "два сло́ва"),
        ("23 слова", "двадцать три сло́ва"),
        ("выделено 4 слова", "выделено четыре сло́ва"),
        ("2 строки", "две строки́"),
        ("24 строки", "двадцать четыре строки́"),
        ("1 слово", "одно слово"),
        ("1 окно", "одно окно"),
        ("21 сообщение", "двадцать одно сообщение"),
        ("1 устройство", "одно устройство"),
        ("1 имя", "одно имя"),
        ("11 сообщений", "одиннадцать сообщений"),
        ("1 минута", "одна минута"),
        ("от 1 до 5", "от один до пять"),
        ("1, окно", "один, окно"),
        ("я отменю подписку", "я отменю́ подписку"),
    ] {
        assert_eq!(raw_one(text), raw_one(spoken), "{text}");
    }
    assert_ne!(raw_one("до начала"), raw_one("до начала́"));
    assert_ne!(raw_one("3 слова"), raw_one("3 слова́"));
}

#[test]
fn interface_labels_and_line_navigation() {
    for (text, accented) in [
        ("конец строки", "конец строки́"),
        ("начало текущей строки", "начало текущей строки́"),
        ("пустые строки", "пустые стро́ки"),
        ("вы уверены", "вы уве́рены"),
        ("ползунок", "ползуно́к"),
        ("пользовательские настройки", "по́льзовательские настройки"),
        ("перемещение", "перемеще́ние"),
        ("включить подсказки", "включить подска́зки"),
    ] {
        assert_eq!(raw_one(text), raw_one(accented), "{text}");
    }
    assert_ne!(raw_one("конец стро́ки"), raw_one("конец строки"));
    for (text, expected) in [
        ("контекст", "#k^NTekst#"),
        ("индикатор", "#$ND$kat@r#"),
        ("контейнер", "#k^ntEjN$r#"),
        ("подробнее", "#p^drobN$#"),
        ("общее", "#opW$#"),
        ("следующая", "#CLedJYW$#"),
        ("следующее", "#CLedJYW$#"),
        ("быстрее", "#bIstRe$#"),
        ("рабочая", "#r^boQ$@#"),
    ] {
        assert_eq!(raw_one(text), expected, "{text}");
    }
}

#[test]
fn consonant_clusters_and_function_words_follow_their_context() {
    for (text, expected) in [
        ("подсказки", "#p^ckasK$#"),
        ("средства", "#sRectv@#"),
        ("детский", "#DecK$j#"),
        ("открыть чат", "#^tkryQAt#"),
        ("открыть, чат", "#^tkryT#|#QAt#"),
        ("двадцать четыре", "#dvac@Q$tyR$#"),
        ("будет читать", "#buD$tQ$taT#"),
        ("автомобиль", "#^ft@m^BiL#"),
        ("вы уверены", "#vIJVeR$nI#"),
        ("вы увере́ны", "#vIJV$RenI#"),
        ("вы", "#vy#"),
        ("на столе", "#n@st^Le#"),
        ("на стол", "#n^stol#"),
    ] {
        assert_eq!(raw_one(text), expected, "{text}");
    }
    assert!(raw_one("подсветка").starts_with("#p^ts"));
    assert!(raw_one("отключение").starts_with("#^tk"));
}

#[test]
fn loanword_hardness_does_not_override_vowel_reduction() {
    assert_eq!(raw_one("синтез"), "#CintIs#");
    assert_eq!(raw_one("интернет"), "#$ntIrnEt#");
    assert_eq!(raw_one("тембр"), "#tEmbr#");
    assert_eq!(raw_one("панель задач"), "#p^nELz^daQ#");
    assert_eq!(raw_one("высота голоса"), "#vIs^tagol@s@#");
    assert_eq!(
        raw_one("выбора синтезаторов"),
        raw_one("вы́бора синтеза́торов")
    );
    assert!(raw_one("синтези́руйте").ends_with("T$#"));
    assert_eq!(
        raw_lines("Выбор синтезатора диалог"),
        ["#vyb@rC$ntIzat@r@D$^lok#"]
    );
}

#[test]
fn fricatives_and_unmarked_yo_are_limited_to_their_lexical_forms() {
    for word in [
        "легкая",
        "легкое",
        "легкие",
        "легкого",
        "легкость",
        "легкостью",
    ] {
        assert_eq!(
            raw_one(word),
            raw_one(&word.replacen('е', "ё", 1)),
            "{word}"
        );
    }
    for (word, expected) in [
        ("легко", "#L$xko#"),
        ("легковой", "#L$xk^voj#"),
        ("мягкость", "#MAxk@CT#"),
        ("мягче", "#MAxQ$#"),
        ("скучно", "#skuSn@#"),
        ("нарочно", "#n^roSn@#"),
        ("ничто", "#N$Sto#"),
        ("нечто", "#NeQt@#"),
    ] {
        assert_eq!(raw_one(word), expected, "{word}");
    }
    assert!(raw_one("конечный").contains("Qn"));
    assert_ne!(raw_one("легка́я"), raw_one("лёгкая"));
}

#[test]
fn english_accessibility_terms_have_explicit_readings() {
    assert_eq!(raw_one("Braille"), "#brEjl#");
    assert_eq!(raw_one("Cloud"), "#klaJt#");
    assert_eq!(raw_one("Refresh"), "#R$frES#");
    assert_eq!(raw_one("Python 3"), raw_one("Python три"));
    assert_eq!(raw_one("R"), "#ar#");
    assert_eq!(raw_one("RTR"), "#or#|#Ti#|#or#");
    assert_eq!(raw_one("Ctrl+S"), "#Ci#|#Ti#|#Hr#|#ElpLUsEs#");
    assert_eq!(raw_one("Expanded"), "#$kspEnD$t#");
    assert_eq!(raw_one("Context"), "#kontEkst#");
    assert_eq!(raw_one("Braille 3"), raw_one("Braille три"));
}

#[test]
fn raw_phones_known_words() {
    let cases = [
        ("Привет", "#pR$Vet#"),
        ("мама", "#mam@#"),
        ("тихо", "#Tix@#"),
        ("столица", "#st^Lic@#"),
        ("двадцать", "#dvac@T#"),
        ("находится", "#n^xoD$c@#"),
        ("пожалуйста", "#p^ZalJst@#"),
        ("России", "#r^Ci#"),
        ("сегодня", "#C$vodN$#"),
        ("каша", "#kaSI#"),
        ("улица", "#uL$c@#"),
        ("язык", "#j$zyk#"),
        ("твоя", "#tv^jA#"),
        ("синяя", "#CiN$@#"),
        ("что", "#Sto#"),
        ("поезд", "#po$st#"),
        ("чисто", "#Qist@#"),
    ];
    for (text, want) in cases {
        assert_eq!(raw_one(text), want, "text {text}");
    }
}

#[test]
fn navigation_words_match_explicit_stress() {
    for (word, marked) in [
        ("выполнить", "вы́полнить"),
        ("выделить", "вы́делить"),
        ("успешно", "успе́шно"),
        ("воспроизведения", "воспроизведе́ния"),
        ("плавности", "пла́вности"),
        ("отдельными", "отде́льными"),
        ("переходов", "перехо́дов"),
        ("пробела", "пробе́ла"),
        ("произношение", "произноше́ние"),
        ("запущена", "запу́щена"),
        ("запуск", "за́пуск"),
        ("запуска", "за́пуска"),
        ("запускать", "запуска́ть"),
        ("автозапуске", "автоза́пуске"),
        ("перезапуск", "переза́пуск"),
        ("перезапусками", "переза́пусками"),
        ("перезапустить", "перезапусти́ть"),
        ("адресная", "а́дресная"),
        ("минувший", "мину́вший"),
        ("драйвером", "дра́йвером"),
        ("буферах", "бу́ферах"),
        ("отклику", "о́тклику"),
        ("модем", "моде́м"),
        ("модемов", "моде́мов"),
        ("отключены", "отключены́"),
        ("синтезатора", "синтеза́тора"),
        ("необходимо", "необходи́мо"),
        ("словарь", "слова́рь"),
        ("проверки", "прове́рки"),
    ] {
        assert_eq!(raw_one(word), raw_one(marked), "{word}");
    }
    assert!(raw_one("изменён").starts_with("#$"));
    assert!(raw_one("на улице").starts_with("#n^"));
    assert!(raw_one("по дороге").starts_with("#p@"));
    assert!(raw_one("по до́роге").starts_with("#p^"));
    assert_eq!(raw_one("на"), "#na#");
    assert_eq!(raw_one("checked"), "#Qekt#");
    assert_eq!(raw_one("try"), "#traj#");
}

#[test]
fn natural_homograph_stress_default() {
    assert_eq!(raw_one("дела"), "#D$la#");
    assert_eq!(raw_one("Как дела?"), "#kagD$la# ?");
}

#[test]
fn sibilant_and_ts_reduction() {
    assert_eq!(raw_one("жара"), "#Z^ra#");
    assert_eq!(raw_one("шары"), "#S^ry#");
    assert_eq!(raw_one("жена"), "#ZIna#");
    assert_eq!(raw_one("шоколад"), "#SIk^lat#");
    assert_eq!(raw_one("цапля"), "#capL$#");
    assert_eq!(raw_one("учиться"), "#JQic@#");
}

#[test]
fn pause_and_punctuation_segments() {
    assert_eq!(
        raw_lines("Привет, как дела?"),
        vec!["#pR$Vet#|#kagD$la# ?".to_string()]
    );
    assert_eq!(
        raw_lines("Москва — столица России."),
        vec!["#m^skva#|#st^Lic@r^Ci#".to_string()]
    );
    assert_eq!(raw_one("Как хорошо!"), "#kakx@r^So# !");
}

#[test]
fn numbers_abbreviations_and_hyphen() {
    let nums = raw_one("один два три");
    assert_eq!(nums, "#^DindvatRi#");
    let year = raw_one("В 2026 году мы поедем в Санкт-Петербург.");
    assert!(year.contains("dvac@T"));
    assert!(year.contains("SIstom"));
    assert_eq!(
        year.matches('#').count(),
        2,
        "hyphenated word stays one word: {year}"
    );
    let abbr = raw_one("т.д.");
    assert!(!abbr.is_empty());
    assert!(abbr.starts_with('#') && abbr.ends_with('#'));
}

#[test]
fn voicing_assimilation_raw() {
    assert_eq!(raw_one("в кафе"), "#fk^fE#");
}

#[test]
fn english_and_mixed_text_preserve_words() {
    assert_eq!(raw_one("Hello"), "#xIloJ#");
    assert_eq!(raw_one("read"), "#Rit#");
    assert!(raw_one("Yesterday I read").ends_with("REt#"));
    let mixed = raw_one("Откройте Settings и выберите Sound");
    assert!(mixed.contains("sET$ns"));
    assert!(mixed.ends_with("saJnt#"));
    assert!(raw_one("Ctrl+S").contains("Es"));
    assert_eq!(raw_one("README.md"), "#RidMi#|#Em#|#Di#");
    assert!(raw_one("Keyboard firmware").len() > 10);
    assert!(raw_one("HTTP").len() > 6);
}

#[test]
fn reductions_and_clusters_in_navigation_words() {
    for (word, expected) in [
        ("ссылка", "#sylk@#"),
        ("отчёт", "#^QOt#"),
        ("сообщение", "#s^pWeN$#"),
        ("сообщений", "#s^pWeN$j#"),
        ("поддержка", "#p^DerSk@#"),
        ("уровень", "#ur@V$N#"),
        ("семья", "#C$MjA#"),
        ("экран", "#Ikran#"),
        ("словарь", "#sl^vaR#"),
        ("курсор", "#kJrsor#"),
        ("маяк", "#m^jAk#"),
        ("мягкий", "#MAXK$j#"),
        ("метро", "#M$tro#"),
        ("пятьдесят", "#P$D$CAt#"),
    ] {
        assert_eq!(raw_one(word), expected, "{word}");
    }
}

#[test]
fn english_stems_keep_their_vowels_and_pronounced_endings() {
    for (word, expected) in [
        ("arrives", "#Irajfs#"),
        ("boxes", "#bokC$s#"),
        ("presses", "#prEC$s#"),
        ("closes", "#kloJw$s#"),
        ("jumped", "#dZampt#"),
        ("scanning", "#skEN$nk#"),
        ("sending", "#sEnD$nk#"),
        ("arriving", "#IrajV$nk#"),
        ("added", "#ED$t#"),
        ("watched", "#voQt#"),
        ("watches", "#voQ$s#"),
        ("tried", "#trajt#"),
    ] {
        assert_eq!(raw_one(word), expected, "{word}");
    }
    assert!(zarya_tts::selector::is_vowel_raw('H'));
    assert_eq!(raw_one("phone"), "#foJn#");
    assert_eq!(raw_one("window"), "#VindHJ#");
}

#[test]
fn explicit_stress_large_numbers_and_percent() {
    assert_ne!(raw_one("за́мок"), raw_one("замо́к"));
    assert_eq!(raw_one("1 234"), raw_one("1234"));
    assert_eq!(raw_one("1\u{202f}234"), raw_one("1234"));
    assert_ne!(raw_one("15%"), raw_one("15"));
    assert_ne!(raw_one("18446744073709551616"), raw_one("0"));
    assert_eq!(raw_one("5 лет"), raw_one("пять лет"));
}

#[test]
fn character_names_and_spell_mode() {
    for c in "бйъьAqZ012!?.,:;@#₽%+-_()[]{}<>/∑π🙂\t\n ".chars() {
        let spoken = raw_one(&c.to_string());
        assert!(
            spoken.starts_with('#') && spoken.len() > 2,
            "{c:?} => {spoken:?}"
        );
    }
    assert_eq!(raw_one("."), raw_one("то́чка"));
    assert_eq!(raw_one("ъ"), raw_one("твёрдый знак"));
    assert_eq!(raw_one("A"), raw_one("эй"));
    assert_eq!(raw_one("-"), raw_one("тире́"));
    assert_eq!(raw_one("/"), raw_one("слэш"));
    assert_eq!(raw_one("&"), raw_one("энд"));
    assert_eq!(raw_one("л"), "#EL#");
    assert_eq!(raw_one("и"), "#i#");
    for symbol in "аиолмнрсуфэFHLMNSX".chars() {
        assert!(!raw_one(&symbol.to_string()).contains('?'), "{symbol}");
    }
    assert_eq!(raw_one("O"), "#oJ#");
    assert_eq!(raw_one("Q"), "#kjU#");
    assert_eq!(raw_one("ь"), "#MAXK$jznak#");
    assert_eq!(raw_one("E"), "#i#");
    assert_eq!(raw_one("ч"), "#QA#");
    assert_eq!(raw_one("е\u{308}"), raw_one("ё"));
    assert_eq!(raw_one("и\u{306}"), raw_one("й"));
    for symbol in ["а", "ё", "Z", "8", "=", "!", "?", "❤\u{fe0f}"] {
        assert_eq!(raw_one(&format!("  {symbol}  ")), raw_one(symbol));
    }
    assert_eq!(raw_one("?"), raw_one("знак вопро́са"));
    assert_eq!(raw_one("^"), raw_one("циркумфле́кс"));
    assert_eq!(raw_one("$"), raw_one("знак до́ллара"));
    assert_eq!(raw_one("£"), raw_one("знак фу́нта"));
    assert_eq!(raw_one("="), raw_one("знак равно́"));
    assert_eq!(raw_one("❤\u{fe0f}"), raw_one("се́рдце"));
    let spelling = zarya_tts::characters::spell_text("Б2?");
    assert_eq!(spelling, "бэ, два, знак вопро́са");
    let spell = zarya_tts::characters::spell_text;
    assert_eq!(spell("Е\u{308}и\u{306}а\u{301}❤\u{fe0f}"), spell("Ёйа❤"));
    assert_eq!(spell("'’"), "апостро́ф, закрыва́ющий апостро́ф");
    assert!(raw_lines(&spelling).len() == 1);
}

#[test]
fn abbreviated_quantities_agree_with_their_numbers() {
    for (short, full) in [
        ("1 руб.", "один рубль"),
        ("22 руб.", "двадцать два рубля"),
        ("11 руб.", "одиннадцать рублей"),
        ("21 коп.", "двадцать одна копейка"),
        ("2 коп.", "две копейки"),
        ("5кг", "пять килограммов"),
        ("5 см.", "пять сантиметров"),
        ("см. рисунок", "смотри рисунок"),
        ("1,5 км", "1,5 километра"),
        ("21 МБ", "двадцать один эм бэ"),
        ("32МБ", "тридцать два эм бэ"),
        ("2 км/ч", "два километра в час"),
        ("1 ч. 2 мин.", "один час две минуты"),
        ("г. Москва, д. 5", "город Москва, дом пять"),
        ("Сейчас 18:07", "сейчас восемнадцать, ноль семь"),
    ] {
        assert_eq!(raw_lines(short), raw_lines(full), "{short}");
    }
}

#[test]
fn common_phone_and_media_terms() {
    for (word, explicit) in [
        ("звонок", "звоно́к"),
        ("звонки", "звонки́"),
        ("всплывающее", "всплыва́ющее"),
        ("профиль", "про́филь"),
        ("словарный", "слова́рный"),
        ("перезвоните", "перезвони́те"),
    ] {
        assert_eq!(raw_one(word), raw_one(explicit), "{word}");
    }
    assert_eq!(raw_one("видео"), "#ViD$H#");
    assert_eq!(raw_one("радио"), "#raD$H#");
    assert_eq!(raw_one("питание"), "#P$taN$#");
    assert_eq!(raw_one("поёт"), "#p^jOt#");
    assert_eq!(raw_one("её"), "#j$jO#");
}

#[test]
fn cyrillic_letter_lists_initials_and_prepositions() {
    assert_eq!(raw_one("А Б В"), "#?abEvE#");
    assert_eq!(raw_one("А, Б, В"), "#?a#|#bE#|#vE#");
    assert!(raw_one("буква Б").ends_with("bE#"));
    assert!(raw_one("В Москве").starts_with("#vm"));
    assert_eq!(raw_lines("Г. П. Петров").len(), 1);
    assert!(raw_one("Г. П. Петров").starts_with("#gEpE"));
    assert!(raw_one("с Д. Ивановым").starts_with("#zdE"));
    assert!(raw_one("Иванов И. И.").ends_with("?i?i#"));
    assert_eq!(raw_lines("Пункт Б. Затем пункт В.").len(), 2);
    assert!(raw_one("Нажмите А и В").ends_with("vE#"));
}

#[test]
fn two_word_homograph_context_respects_explicit_stress() {
    assert_eq!(raw_one("вошёл в замок"), raw_one("вошёл в за́мок"));
    assert_eq!(raw_one("вставил в замок"), raw_one("вставил в замо́к"));
    assert_ne!(raw_one("вошёл в замок"), raw_one("вошёл в замо́к"));
}

#[test]
fn spelling_breaks_and_dictionary_pronunciations() {
    let mut dict = g2p::builtin_dictionary();
    for text in ["PDF", "pdf", "Открыть PDF"] {
        let segments = g2p::text_to_segments(text, &dict);
        let pauses: Vec<_> = segments
            .iter()
            .flat_map(|seg| &seg.items)
            .filter_map(|t| match t {
                TargetItem::PauseMs(ms) => Some(*ms),
                _ => None,
            })
            .collect();
        assert_eq!(pauses, [260, 260], "{text}");
    }
    assert_eq!(raw_one("МГУ"), "#?EmgE?u#");
    dict.insert_phones("pdf", &["p", "a", "f"]);
    assert!(!g2p::text_to_segments("PDF", &dict)[0]
        .items
        .iter()
        .any(|t| matches!(t, TargetItem::PauseMs(_))));
}

#[test]
fn product_numbers_and_version_fields_keep_their_own_rhythm() {
    assert_eq!(
        raw_one("Windows 10 version 22"),
        raw_one("Windows десять, version двадцать два")
    );
    assert_eq!(
        raw_one("Android 14 Сборка 3.4"),
        raw_one("Android четырнадцать, сборка три четыре")
    );
    assert!(!raw_one("Version 3.1.4").contains('|'));
    assert!(!raw_one("10 version updates").contains('|'));
    assert_eq!(raw_one("Порт COM3 открыт"), raw_one("Порт ком три открыт"));
    assert_eq!(raw_one("SIM 2"), raw_one("сим два"));
    assert_eq!(raw_one("COM1"), "#kom^Din#");
    assert!(raw_one("LPT1").contains('|'));
    assert_eq!(raw_one("рыцарские замки"), raw_one("рыцарские за́мки"));
    assert_eq!(raw_one("сменить замки"), raw_one("сменить замки́"));
}

#[test]
fn technical_names_and_numbers_stay_in_one_phrase() {
    assert_eq!(raw_lines("C:\\Users\\Public"), raw_lines("C: Users Public"));
    let filename = raw_lines("test-v2.zip");
    assert_eq!(filename.len(), 1);
    assert_eq!(filename, ["#tEstVidva#|#wip#"]);
    assert_eq!(raw_lines("info@example.org").len(), 1);
    assert_eq!(raw_lines("версия 1.2.3").len(), 1);
    assert_eq!(raw_one("версия 2.4.1"), raw_one("версия два четыре один"));
    assert_eq!(raw_one("версия 1.02"), raw_one("версия один, ноль два"));
    assert_eq!(
        raw_one("IP 10.0.0.1"),
        raw_one("IP десять точка ноль точка ноль точка один")
    );
    assert_eq!(raw_one("увидел замок"), raw_one("увидел за́мок"));
    assert_eq!(raw_one("сколько стоит"), raw_one("сколько сто́ит"));
    assert_eq!(raw_one("-15"), raw_one("минус 15"));
    assert_eq!(raw_one("007"), raw_one("ноль ноль семь"));
    assert_eq!(
        raw_one("+7 900 123 45 67"),
        raw_one("плюс семь девятьсот сто двадцать три сорок пять шестьдесят семь")
    );
    assert_eq!(raw_one("в 12:00"), raw_one("в двенадцать, ноль ноль"));
    assert_eq!(raw_one("01:05:07"), raw_one("один, ноль пять, ноль семь"));
    assert_eq!(raw_one("Формат PDF"), raw_one("Формат P, D, F"));
    assert_eq!(raw_one("Open 15 files"), raw_one("Open пятнадцать files"));
    assert_eq!(raw_one("Цена $15"), raw_one("Цена 15 долларов"));
    assert_eq!(raw_one("Цена 15$"), raw_one("Цена 15 долларов"));
    assert_eq!(
        raw_one("Pay $15 now"),
        raw_one("Pay пятнадцать долларов now")
    );
    assert_eq!(
        raw_one("Save 15% today"),
        raw_one("Save пятнадцать процентов today")
    );
}

#[test]
fn file_extensions_and_mail_keep_distinct_boundaries() {
    let dict = g2p::builtin_dictionary();
    let gaps = |text| {
        let segments = g2p::text_to_segments(text, &dict);
        assert_eq!(segments.len(), 1, "{text}");
        segments[0]
            .items
            .iter()
            .filter_map(|item| match item {
                TargetItem::PauseMs(ms) => Some(*ms),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    for text in ["file.txt", "данные.txt", "report.TXT", "2025.txt"] {
        assert_eq!(gaps(text), [200, 260, 260], "{text}");
        assert!(raw_one(text).ends_with("|#Ti#|#Eks#|#Ti#"), "{text}");
    }
    assert_eq!(gaps("версия 1.02"), [200]);
    assert_eq!(gaps("Version 2.15"), [200]);
    assert_eq!(gaps("Версия 1.2"), []);
    assert_eq!(gaps("Версия 1.2.3"), []);
    assert_eq!(gaps("test@mail.ru"), [140, 260, 260, 260]);
    assert_eq!(raw_one("user.name@example.org").matches("toQk").count(), 2);
    assert_eq!(
        raw_one("данные.txt test@mail.ru").matches("toQk").count(),
        1
    );
    assert_eq!(raw_one("a.unlisted").matches("toQk").count(), 1);
    assert_eq!(
        raw_one("Version 3.14"),
        raw_one("Version три, четырнадцать")
    );
}

#[test]
fn perfective_and_imperfective_have_different_stress() {
    for (word, marked) in [
        ("продолжи", "продо́лжи"),
        ("продолжил", "продо́лжил"),
        ("продолжила", "продо́лжила"),
        ("продолжили", "продо́лжили"),
        ("продолжило", "продо́лжило"),
        ("продолжала", "продолжа́ла"),
    ] {
        assert_eq!(raw_one(word), raw_one(marked), "{word}");
    }
}

#[test]
fn derived_forms_keep_stress_on_the_verbal_suffix() {
    for (word, explicit) in [
        ("запланирована", "заплани́рована"),
        ("скопирована", "скопи́рована"),
        ("запрограммировано", "запрограмми́ровано"),
        ("протестировали", "протести́ровали"),
        ("архивирование", "архиви́рование"),
        ("переформировать", "переформирова́ть"),
        ("сформированными", "сформиро́ванными"),
        ("формированием", "формирова́нием"),
        ("информирование", "информи́рование"),
        ("натренирована", "натрениро́вана"),
        ("тренировались", "тренирова́лись"),
        ("отсортировать", "отсортирова́ть"),
        ("сгруппировано", "сгруппиро́вано"),
        ("замаскированной", "замаскиро́ванной"),
        ("форматированию", "формати́рованию"),
    ] {
        assert_eq!(raw_one(word), raw_one(explicit), "{word}");
    }
}

#[test]
fn numerals_keep_the_voice_language_across_latin_words() {
    for (input, spoken) in [
        ("Page 1 of 5", "Page один of пять"),
        ("read 007 now", "read ноль ноль семь now"),
        ("Press F12 now", "Press F двенадцать now"),
        ("Open version 2.0.5 now", "Open version два ноль пять now"),
        ("Read 2,5 now", "Read две целых пять десятых now"),
        ("The time is 12:45", "The time is двенадцать, сорок пять"),
        ("Save 1% now", "Save один процент now"),
        ("Open 2 files и 5 папок", "Open два files и пять папок"),
    ] {
        assert_eq!(raw_lines(input), raw_lines(spoken), "{input}");
    }
}

#[test]
fn symbols_with_spaces_and_math_operators_are_spoken() {
    for (input, spoken) in [
        ("Альфа & Бета", "Альфа энд Бета"),
        ("Hello @ world", "Hello эт world"),
        ("№ 42", "но́мер сорок два"),
        ("5 + 2 = 7", "пять плюс два равно́ семь"),
        ("5 - 2 = 3", "пять минус два равно́ три"),
        ("5 − 2", "пять минус два"),
        ("5 <= 7", "5 ≤ 7"),
        ("6>=3", "6 ≥ 3"),
        ("7!=2", "семь не равно́ два"),
        ("строка → конец", "строка стре́лка впра́во конец"),
        ("Знак \\", "Знак обра́тный слэш"),
        ("$12", "двенадцать долларов"),
        ("\u{20bd}25", "двадцать пять рублей"),
        ("5*2", "пять умно́жить на два"),
        ("2 < 5", "два ме́ньше чем пять"),
        ("30°C", "тридцать градусов по це́льсию"),
        ("21°", "двадцать один градус"),
        ("5 °С", "пять градусов по це́льсию"),
        ("3 °север", "три градуса север"),
        ("a_b", "a подчёркивание b"),
    ] {
        assert_eq!(raw_lines(input), raw_lines(spoken), "{input}");
    }
    assert_ne!(raw_one("test.org"), raw_one("test точка org"));
    assert!(raw_one("user@test.org").contains("toQk"));
}
