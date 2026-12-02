use super::*;

/// The AcroForm fields these tests' scripts read and write: prices, a quantity, a total, a ZIP
/// code, a check box and a drop-down with shown and saved items.
fn fields() -> Vec<FieldState> {
    let mut agree = FieldState::new("agree", FieldType::CheckBox, vec![]);
    agree.options = vec![("Yes".into(), "Yes".into())];
    let mut size = FieldState::new("size", FieldType::ComboBox, vec!["m".into()]);
    size.options = vec![("s".into(), "Small".into()), ("m".into(), "Medium".into()), ("l".into(), "Large".into())];
    vec![
        FieldState::new("price", FieldType::Text, vec!["12.5".into()]),
        FieldState::new("qty", FieldType::Text, vec!["4".into()]),
        FieldState::new("total", FieldType::Text, vec![]),
        FieldState::new("zip", FieldType::Text, vec!["02134".into()]),
        agree,
        size,
    ]
}

/// Provide synthetic document metadata and page boxes for isolated JavaScript API tests.
fn doc() -> DocInfo {
    DocInfo { file_name: "order.pdf".into(), num_pages: 3, page: 0, info: vec![("title".into(), "Order".into())], ..Default::default() }
}

/// Run AcroForm JavaScript `script` for `event` on these tests' document and fields.
fn go(script: &str, event: &Event) -> Outcome {
    run(script, event, &doc(), &fields(), &[], Limits::default())
}

#[test]
fn calculate_now_reports_errors_and_continues() {
    let calculations = vec![(0, "getField('price').value = 'partial'; throw new Error('broken');".into()), (1, "event.value = 'ok';".into())];
    let state = Arc::new(vec![
        FieldState::new("bad", FieldType::Text, vec![]),
        FieldState::new("good", FieldType::Text, vec![]),
        FieldState::new("price", FieldType::Text, vec![]),
    ]);
    let outcome = run_shared_calculations(
        "calculateNow(); console.println('continued');",
        &Event::doc("Console"),
        &doc(),
        state,
        &[],
        &calculations,
        Limits::default(),
    );
    assert_eq!(outcome.error, None);
    assert!(outcome.console.iter().any(|line| line.contains("Calculate bad: Error: broken")), "{outcome:?}");
    assert!(outcome.console.iter().any(|line| line == "continued"), "{outcome:?}");
    assert_eq!(outcome.changed.iter().find(|field| field.name == "good").unwrap().value, ["ok"]);
    assert!(outcome.changed.iter().all(|field| field.name != "price"), "{outcome:?}");
    assert_eq!(outcome.formatted, BTreeSet::from(["good".into()]));
}

#[test]
fn calculate_now_sets_read_only_fields_and_handles_hundreds() {
    let mut states = Vec::new();
    let mut calculations = Vec::new();
    for index in 0..300 {
        let name = format!("field{index}");
        let mut state = FieldState::new(name.clone(), FieldType::Text, vec![]);
        state.readonly = true;
        states.push(state);
        calculations.push((index, "event.value = 'calculated';".into()));
    }
    let state = Arc::new(states);
    let outcome =
        run_shared_calculations("calculateNow();", &Event::doc("Console"), &doc(), Arc::clone(&state), &[], &calculations, Limits::default());
    assert_eq!(outcome.error, None, "{outcome:?}");
    assert_eq!(outcome.changed.len(), 300);
    assert!(outcome.changed.iter().all(|field| field.value == ["calculated"] && field.readonly));
}

#[test]
fn caught_calculate_now_recursion_has_a_step_limit() {
    let calculations: Vec<_> = (0..600).map(|index| (index, "try { calculateNow(); } catch (e) {}".into())).collect();
    let state = Arc::new(calculations.iter().map(|(name, _)| FieldState::new(format!("loop{name}"), FieldType::Text, vec![])).collect());
    let outcome = run_shared_calculations("calculateNow();", &Event::doc("Console"), &doc(), state, &[], &calculations, Limits::default());
    assert!(outcome.calculation_limit_exceeded && outcome.error.is_some(), "{outcome:?}");
}

#[test]
fn calculate_scripts_read_fields_and_set_the_value() {
    let o = go("event.value = this.getField('price').value * getField('qty').value;", &Event::field("Calculate", "total", ""));
    assert_eq!(o.error, None);
    assert_eq!(o.value, "50");
    assert!(o.rc);
}

/// An array of field values copies each entry: one long string listed many times is held to
/// the run's byte budget, not copied once per listing.
#[test]
fn an_array_of_values_stops_at_the_byte_budget() {
    let fill = "var s = 'x'; while (s.length < 65536) s += s; var a = []; for (var i = 0; i < N; i++) a.push(s); getField('qty').value = a;";
    let o = go(&fill.replace('N', "600"), &Event::field("Calculate", "total", ""));
    assert!(o.error.as_deref().is_some_and(|e| e.contains("byte limit exceeded")), "{:?}", o.error);
    let o = go(&fill.replace('N', "400"), &Event::field("Calculate", "total", ""));
    assert_eq!(o.error, None);
}

/// `event.value` reads and writes as a plain value, numbers included, and the outcome says whether
/// the script assigned it, even to the value it already had.
#[test]
fn the_outcome_says_whether_the_script_assigned_event_value() {
    let ev = Event::field("Calculate", "total", "7");
    let o = go("event.value = event.value;", &ev);
    assert_eq!((o.value.as_str(), o.value_set), ("7", true));
    let o = go("event.value = 2; event.value += 3; typeof event.value;", &ev);
    assert_eq!((o.value.as_str(), o.value_set, o.result.as_deref()), ("5", true, Some("number")));
    let o = go("var v = event.value; this.getField('price').value = 3;", &ev);
    assert_eq!((o.value.as_str(), o.value_set), ("7", false));
    let o = go("Object.keys(event).indexOf('value') >= 0;", &ev);
    assert_eq!(o.result.as_deref(), Some("true"), "value stays an enumerable property of event");
}

#[test]
/// Expose all supported page boxes in rotated-user-space order using only supplied document geometry.
fn get_page_box_returns_supported_boxes_in_rotated_user_space() {
    let mut document = doc();
    document.page_boxes = vec![
        [
            [10.0, 20.0, 210.0, 320.0],
            [20.0, 30.0, 200.0, 310.0],
            [25.0, 35.0, 195.0, 305.0],
            [30.0, 40.0, 190.0, 300.0],
            [35.0, 45.0, 185.0, 295.0]
        ];
        3
    ];
    document.page_rotations = vec![0, 90, 270];
    let out = run(
        "JSON.stringify([this.getPageBox(), this.getPageBox('Media', 1), this.getPageBox('Art', 2)])",
        &Event::doc("Console"),
        &document,
        &[],
        &[],
        Limits::default(),
    );
    assert_eq!(out.error, None);
    assert_eq!(out.result.as_deref(), Some("[[0,280,180,0],[-10,190,290,-10],[15,165,265,15]]"));
}

#[test]
/// Unknown box names, malformed page indices and pages outside the snapshot produce script errors.
fn get_page_box_rejects_unknown_boxes_and_invalid_pages() {
    for script in
        ["this.getPageBox('BBox')", "this.getPageBox(1)", "this.getPageBox('Crop', -1)", "this.getPageBox('Crop', 1.5)", "this.getPageBox('Crop', 3)"]
    {
        let out = go(script, &Event::doc("Console"));
        assert!(out.error.is_some(), "{script}");
    }
}

#[test]
fn numbers_with_leading_zeros_stay_text() {
    let o = go("event.value = typeof getField('zip').value + ':' + typeof getField('qty').value;", &Event::field("Calculate", "total", ""));
    assert_eq!(o.value, "string:number");
}

/// A validate script refuses a value with `event.rc = false` and says why in a message.
#[test]
fn validate_scripts_reject_with_rc_and_alert() {
    let o = go("if (event.value > 10) { app.alert('Too many'); event.rc = false; }", &Event::field("Validate", "qty", "11"));
    assert!(!o.rc);
    assert_eq!(o.alerts, [Message::plain("Too many")]);
    let o = go("if (event.value > 10) { event.rc = false; }", &Event::field("Validate", "qty", "3"));
    assert!(o.rc);
}

#[test]
fn keystroke_scripts_see_the_change() {
    let mut e = Event::field("Keystroke", "qty", "1");
    e.change = "x".into();
    e.will_commit = false;
    let o = go("event.rc = /^[0-9]*$/.test(event.change);", &e);
    assert!(!o.rc);
}

#[test]
fn scripts_change_other_fields_and_their_properties() {
    let o = go(
        "var t = getField('total'); t.value = 99; t.readonly = true; t.display = display.hidden; \
         getField('agree').checkThisBox(0, true); getField('size').value = 'l'; t.textColor = color.red;",
        &Event::field("Mouse Up", "agree", ""),
    );
    assert_eq!(o.error, None);
    let total = o.changed.iter().find(|f| f.name == "total").unwrap();
    assert_eq!(total.value, ["99"]);
    assert!(total.readonly);
    assert_eq!(total.display, DISPLAY_HIDDEN);
    assert_eq!(total.text_color.as_deref(), Some(&["RGB".to_string(), "1".into(), "0".into(), "0".into()][..]));
    assert_eq!(o.changed.iter().find(|f| f.name == "agree").unwrap().value, ["Yes"]);
    assert_eq!(o.changed.iter().find(|f| f.name == "size").unwrap().value, ["l"]);
}

#[test]
/// Normal captions read/write correctly; unsupported faces cannot partially mutate a button.
fn push_button_caption_methods_read_write_and_reject_other_faces() {
    let mut button = FieldState::new("go", FieldType::Button, vec![]);
    button.caption = Some("Old".into());
    let fields = vec![button, FieldState::new("text", FieldType::Text, vec![])];
    let run = |script: &str| run(script, &Event::field("Mouse Up", "go", ""), &doc(), &fields, &[], Limits::default());
    let got = run("event.value = getField('go').buttonGetCaption();");
    assert_eq!(got.value, "Old");
    let set = run("getField('go').buttonSetCaption('New'); event.value = getField('go').buttonGetCaption();");
    assert_eq!(set.value, "New");
    assert_eq!(set.changed[0].caption.as_deref(), Some("New"));
    assert!(got.changed.is_empty(), "a getter must not change the form");
    for face in ["1", "2", "-1", "0.5", "NaN", "Infinity"] {
        for method in [format!("getField('go').buttonGetCaption({face});"), format!("getField('go').buttonSetCaption('Bad', {face});")] {
            let rejected = run(&method);
            assert!(rejected.error.is_some(), "{method}");
            assert!(rejected.changed.is_empty(), "an invalid face must not mutate the caption");
        }
    }
    assert!(run("getField('text').buttonSetCaption('Bad');").error.is_some());
    assert!(run("getField('text').buttonGetCaption();").error.is_some());
    let cleared = run("getField('go').buttonSetCaption('', 0); event.value = getField('go').buttonGetCaption(0);");
    assert_eq!(cleared.error, None);
    assert_eq!(cleared.value, "");
    assert_eq!(cleared.changed[0].caption.as_deref(), Some(""));
}

#[test]
fn widget_rect_reads_and_writes_a_four_number_array() {
    let o = go(
        "var t = getField('total'); t.rect = [10, 50, 110, 20]; event.value = getField('total').rect.join(',');",
        &Event::field("Mouse Up", "agree", ""),
    );
    assert_eq!(o.error, None);
    assert_eq!(o.value, "10,50,110,20");
    assert_eq!(o.changed.iter().find(|f| f.name == "total").and_then(|f| f.rect), Some([10.0, 50.0, 110.0, 20.0]));
    let o = go("getField('total').rect = [110, 20, 10, 50];", &Event::field("Mouse Up", "agree", ""));
    assert!(o.error.is_some());
    let o = go("getField('total').rect = [0, 0, Infinity, 10];", &Event::field("Mouse Up", "agree", ""));
    assert!(o.error.is_some());
    assert!(o.changed.iter().all(|f| f.name != "total"));
}

#[test]
fn choice_and_check_box_object_model() {
    let o = go(
        "var s = getField('size'); event.value = [s.numItems, s.getItemAt(2, false), s.currentValueIndices, s.valueAsString, \
         getField('agree').value, getField('agree').isBoxChecked(0), s.type].join('|');",
        &Event::field("Calculate", "total", ""),
    );
    assert_eq!(o.value, "3|Large|1|m|Off|false|combobox");
}

#[test]
fn util_printf_printd_and_printx() {
    let o = go(
        "event.value = [util.printf('%,0.2f', 1234567.891), util.printf('%05d|%s|%x', 42, 'hi', 255), util.printf('%,2.2f', 1234.5), \
         util.printd('mmm d, yyyy HH:MM', new Date(2024, 0, 5, 9, 7)), util.printd('dddd', new Date(2024, 0, 5)), \
         util.printx('(999) 999-9999', '5551234567'), util.printx('>AAA', 'abc')].join('|');",
        &Event::field("Calculate", "total", ""),
    );
    assert_eq!(o.error, None);
    assert_eq!(o.value, "1,234,567.89|00042|hi|FF|1.234,50|Jan 5, 2024 09:07|Friday|(555) 123-4567|ABC");
}

#[test]
fn printd_escapes_multibyte_chars() {
    let o = go(
        "event.value = [util.printd('yyyy \\\\é', new Date(2024, 0, 5)), util.printd('\\\\€ yyyy', new Date(2024, 0, 5)), \
         util.printd('\\\\y yyyy', new Date(2024, 0, 5))].join('|');",
        &Event::field("Calculate", "total", ""),
    );
    assert_eq!(o.error, None);
    assert_eq!(o.value, "2024 é|€ 2024|y 2024");
}

fn assert_printf_error(script: &str, message: &str) {
    let o = go(script, &Event::doc("Open"));
    assert!(o.error.as_deref().is_some_and(|e| e.starts_with(message)), "{script}: {:?}", o.error);
}

#[test]
fn util_printf_rejects_large_width() {
    assert_printf_error("util.printf('%99999999999d', 1)", "TypeError: util.printf width or precision exceeds 4096");
}

#[test]
fn util_printf_rejects_large_precision() {
    assert_printf_error("util.printf('%.99999999999f', 1)", "TypeError: util.printf width or precision exceeds 4096");
}

#[test]
fn util_printf_rejects_overflowing_width() {
    assert_printf_error("util.printf('%9999999999999999999999999999999999999999d', 1)", "TypeError: util.printf width or precision exceeds 4096");
}

#[test]
fn util_printf_rejects_overflowing_precision() {
    assert_printf_error("util.printf('%.9999999999999999999999999999999999999999f', 1)", "TypeError: util.printf width or precision exceeds 4096");
}

#[test]
fn util_printf_rejects_limits_for_all_conversions() {
    for conv in ['d', 'f', 's', 'x'] {
        for spec in ["4097", ".4097", "99999999999", ".99999999999"] {
            assert_printf_error(&format!("util.printf('%{spec}{conv}', 1)"), "TypeError: util.printf width or precision exceeds 4096");
        }
    }
}

#[test]
fn util_printf_bounds_total_output() {
    for script in [
        "util.printf('%4096d'.repeat(300), 1)",
        "util.printf('%04096d'.repeat(300), -1)",
        "util.printf('aa'.repeat(524288) + 'a')",
        "util.printf('é'.repeat(524289))",
        "util.printf('%%%%'.repeat(524288) + '%%')",
        "util.printf('%s', 'aa'.repeat(524288) + 'a')",
        "util.printf('%s%s', 'aa'.repeat(524288), 'b')",
    ] {
        assert_printf_error(script, "TypeError: util.printf output exceeds 1048576 bytes");
    }
}

#[test]
fn util_printf_accepts_limits_and_preserves_formats() {
    let o = go(
        "event.value = [util.printf('%4096d', 1).length, util.printf('%04096d', -1).length, \
         util.printf('%.4096f', 1).length, util.printf('%.4096s', 'a'.repeat(4097)).length, \
         util.printf('%4096x', 255).length, util.printf('%.4096x', 255), \
         util.printf('%4096d'.repeat(255) + '%4095d', 1).length, util.printf('%4096d'.repeat(256), 1).length, \
         util.printf('é'.repeat(524288)).length, util.printf('a%%b:%+06d|%4s|%.2s|%x', 42, 'é', 'é界a', 255)].join('|');",
        &Event::field("Calculate", "total", ""),
    );
    assert_eq!(o.error, None);
    assert_eq!(o.value, "4096|4096|4098|4096|4096|FF|1048575|1048576|524288|a%b:+00042|   é|é界|FF");
}

fn assert_array_error(script: &str) {
    let o = go(script, &Event::field("Calculate", "total", ""));
    assert!(o.error.as_deref().is_some_and(|e| e.starts_with("TypeError: array length exceeds 1048576")), "{script}: {:?}", o.error);
    assert!(o.requests.is_empty() && o.changed.is_empty(), "{script}");
}

#[test]
fn reset_form_and_field_setters_refuse_huge_arrays() {
    for script in [
        "this.resetForm(new Array(4294967295))",
        "getField('total').value = new Array(4294967295)",
        "event.target.value = new Array(4294967295)",
        "getField('total').textColor = new Array(4294967295)",
        "getField('total').fillColor = new Array(4294967295)",
    ] {
        assert_array_error(script);
    }
}

#[test]
fn reset_form_and_field_setters_take_arrays_up_to_the_limit() {
    let o = go("this.resetForm(new Array(1 << 20)); getField('total').value = new Array(1 << 20);", &Event::field("Calculate", "total", ""));
    assert_eq!(o.error, None);
    assert!(matches!(&o.requests[..], [Request::Reset(names)] if names.len() == 1 << 20 && names.iter().all(String::is_empty)));
    assert_eq!(o.changed.iter().find(|f| f.name == "total").unwrap().value, [""]);
    assert_array_error("this.resetForm(new Array((1 << 20) + 1))");
    assert_array_error("getField('total').value = new Array((1 << 20) + 1)");
}

#[test]
fn reset_form_and_field_setters_still_read_short_arrays() {
    let mut f = fields();
    f.push(FieldState::new("pick", FieldType::ListBox, vec![]));
    let o = run(
        "this.resetForm(['a', 'b']); getField('pick').value = ['x', 'y', 'z']; getField('total').value = ['x', 'y', 'z'];",
        &Event::field("Calculate", "total", ""),
        &doc(),
        &f,
        &[],
        Limits::default(),
    );
    assert_eq!(o.error, None);
    assert_eq!(o.requests, [Request::Reset(vec!["a".into(), "b".into()])]);
    assert_eq!(o.changed.iter().find(|f| f.name == "pick").unwrap().value, ["x", "y", "z"]);
    assert_eq!(o.changed.iter().find(|f| f.name == "total").unwrap().value, ["x"]);
}

#[test]
fn document_requests_and_console() {
    let o = go(
        "console.println('hello ' + this.documentFileName + ' ' + numPages + ' ' + info.title); this.pageNum = 2; \
         this.resetForm(['qty']); this.print(); app.launchURL('https://example.org'); this.submitForm({cURL: 'https://example.org/f'});",
        &Event::field("Mouse Up", "agree", ""),
    );
    assert_eq!(o.error, None);
    assert_eq!(o.console, ["hello order.pdf 3 Order"]);
    assert_eq!(
        o.requests,
        [
            Request::GoToPage(2),
            Request::Reset(vec!["qty".into()]),
            Request::Print,
            Request::LaunchUrl("https://example.org".into()),
            Request::Submit("https://example.org/f".into())
        ]
    );
}

/// Bytes of text a run handed back in its messages, console lines and requests.
fn kept_bytes(o: &Outcome) -> usize {
    let req = |r: &Request| match r {
        Request::Reset(names) => names.iter().map(String::len).sum(),
        Request::Submit(u) | Request::LaunchUrl(u) | Request::Focus(u) => u.len(),
        _ => 0,
    };
    o.console.iter().map(String::len).sum::<usize>() + o.alerts.iter().map(Message::bytes).sum::<usize>() + o.requests.iter().map(req).sum::<usize>()
}

/// Console lines, messages and requests are capped in number and in bytes, and what is left out is
/// noted.
#[test]
fn exec_menu_item_requests_are_capped_like_other_requests() {
    let o = go("for (var i = 0; i < 12000; i++) app.execMenuItem('Print');", &Event::field("Mouse Up", "agree", ""));
    assert_eq!(o.error, None);
    assert_eq!(o.requests.len(), crate::MAX_EFFECTS);
}

#[test]
fn console_alerts_and_requests_are_capped_in_count_and_bytes() {
    let o = go(
        "var s = 'x'; while (s.length < 8192) s += s; \
         for (var i = 0; i < 1500; i++) { console.println(s); app.alert(s); } \
         var a = []; for (var i = 0; i < 2000; i++) a.push(s); \
         for (var i = 0; i < 5; i++) this.resetForm(a); \
         for (var i = 0; i < 12000; i++) app.launchURL('u');",
        &Event::field("Mouse Up", "agree", ""),
    );
    assert_eq!(o.error, None);
    assert!(o.console.len() <= crate::MAX_CONSOLE + 1, "{} console lines", o.console.len());
    assert!(o.alerts.len() <= crate::MAX_ALERTS, "{} alerts", o.alerts.len());
    assert!(o.requests.len() <= crate::MAX_EFFECTS, "{} requests", o.requests.len());
    assert!(o.console.iter().chain(o.alerts.iter().map(|m| &m.text)).all(|m| m.chars().count() <= 4_097));
    assert!(kept_bytes(&o) <= crate::limits::MAX_PAYLOAD, "{} bytes kept", kept_bytes(&o));
    assert!(o.console.last().is_some_and(|l| l.contains("left out")), "{:?}", o.console.last());
}

/// The message `app.alert(args)` shows, from a button's Mouse Up script.
fn alerted(args: &str) -> Message {
    let o = go(&format!("app.alert({args});"), &Event::field("Mouse Up", "agree", ""));
    assert_eq!(o.error, None, "{args}");
    assert_eq!(o.alerts.len(), 1, "{args}");
    o.alerts.into_iter().next().unwrap_or_default()
}

/// `app.alert(cMsg, nIcon, nType, cTitle)` keeps every icon and button set the JavaScript for
/// Acrobat API Reference numbers, and the title.
#[test]
fn app_alert_keeps_its_title_icon_and_buttons() {
    let icons = [MessageIcon::Error, MessageIcon::Warning, MessageIcon::Question, MessageIcon::Status];
    let buttons = [MessageButtons::Ok, MessageButtons::OkCancel, MessageButtons::YesNo, MessageButtons::YesNoCancel];
    for (i, icon) in icons.iter().enumerate() {
        for (b, kind) in buttons.iter().enumerate() {
            let m = alerted(&format!("'Sure?', {i}, {b}, 'Order form'"));
            assert_eq!(m, Message { text: "Sure?".into(), title: Some("Order form".into()), icon: *icon, buttons: *kind }, "{i} {b}");
        }
    }
    // Only the message: no title, the Error icon and the OK button, the defaults.
    assert_eq!(alerted("'Saved'"), Message::plain("Saved"));
    assert_eq!(alerted("'Saved', 3"), Message { icon: MessageIcon::Status, ..Message::plain("Saved") });
}

/// The single-object form names the same parameters, in any order, and reads nothing else.
#[test]
fn app_alert_reads_the_object_form() {
    let m = alerted("{ cTitle: 'Order form', nType: 2, cMsg: 'Clear the rows?', nIcon: 2, bBeep: true }");
    assert_eq!(
        m,
        Message { text: "Clear the rows?".into(), title: Some("Order form".into()), icon: MessageIcon::Question, buttons: MessageButtons::YesNo }
    );
    assert_eq!(alerted("{ cMsg: 'Done' }"), Message::plain("Done"));
}

/// An object without `cMsg` isn't the object form: it is the message itself, as text, so a
/// String object or a caught error shows what it says; the same for `app.launchURL` and `cURL`.
#[test]
fn objects_that_name_no_parameter_are_the_message_itself() {
    assert_eq!(alerted("new String('Saved')"), Message::plain("Saved"));
    let o = go("try { throw new Error('No such field'); } catch (e) { app.alert(e); }", &Event::field("Mouse Up", "agree", ""));
    assert_eq!(o.alerts.first().map(|m| m.text.as_str()), Some("Error: No such field"), "{o:?}");
    let o = go("app.launchURL(new String('https://example.com/form'));", &Event::field("Mouse Up", "agree", ""));
    assert_eq!(o.requests, vec![Request::LaunchUrl("https://example.com/form".into())], "{o:?}");
}

/// An icon or button number that isn't one of the four (fractional, negative, too large, not a
/// number, or a value that can't be converted) is the default, and the message still shows;
/// a number given as text counts.
#[test]
fn app_alert_falls_back_on_bad_icon_and_button_numbers() {
    for bad in ["4", "-1", "1.5", "NaN", "Infinity", "'x'", "{}", "Symbol('s')", "null", "undefined"] {
        let m = alerted(&format!("'Hi', {bad}, {bad}, ''"));
        assert_eq!(m, Message::plain("Hi"), "{bad}");
    }
    assert_eq!(alerted("'Hi', '2', '3'"), Message { icon: MessageIcon::Question, buttons: MessageButtons::YesNoCancel, ..Message::plain("Hi") });
    // Every call still answers OK (1) until answers are asked for (#4291).
    let o = go("event.value = String(app.alert('Delete?', 2, 2));", &Event::field("Mouse Up", "agree", ""));
    assert_eq!(o.value, "1");
}

/// A title is cut to a message's length like the text, and both are charged to the run's byte
/// budget: titles can't carry more text out than messages can.
#[test]
fn app_alert_titles_are_clipped_and_charged() {
    use crate::host::Host;
    let m = alerted("'Hi', 0, 0, new Array(100000).join('t')");
    assert!(m.title.as_deref().is_some_and(|t| t.chars().count() <= 4_097), "{:?}", m.title.as_ref().map(String::len));
    // The title's bytes count against the budget with the text's, and a message the budget
    // has no room for is left out and counted.
    let mut h = Host {
        event_name: "Open".into(),
        icons: Vec::new(),
        objects: Default::default(),
        field_keys: Default::default(),
        fields: Arc::new(Vec::new()),
        changed: BTreeSet::new(),
        formatted: BTreeSet::new(),
        alerts: Vec::new(),
        console: Vec::new(),
        requests: Vec::new(),
        doc: doc(),
        calculations: Vec::new(),
        calculate_depth: 0,
        calculation_evaluations: 0,
        calculation_limit_exceeded: false,
        calculation_work: 0,
        current_event: JsValue::undefined(),
        reset_calls: 0,
        reset_limit_exceeded: false,
        kept: 0,
        retained: 0,
        dropped: 0,
        layers_changed: Default::default(),
    };
    h.alert(Message { title: Some("Order form".into()), ..Message::plain("Saved") });
    assert_eq!(h.kept, "Saved".len() + "Order form".len());
    h.kept = crate::limits::MAX_PAYLOAD - "Saved".len();
    h.alert(Message { title: Some("T".into()), ..Message::plain("Saved") });
    assert_eq!((h.alerts.len(), h.dropped), (1, 1), "a title past the budget leaves its message out");
}

#[test]
fn printd_reads_a_long_literal_run_in_linear_work() {
    crate::PRINTD_SCANNED.store(0, std::sync::atomic::Ordering::Relaxed);
    let o = go("event.value = util.printd(new Array(20001).join('x'), new Date(2024, 0, 5)).length;", &Event::field("Calculate", "total", ""));
    assert_eq!(o.error, None);
    assert_eq!(o.value, "20000");
    // Other tests format short dates at the same time; they add a few dozen bytes at most.
    let scanned = crate::PRINTD_SCANNED.load(std::sync::atomic::Ordering::Relaxed);
    assert!(scanned < 40_000, "printd scanned {scanned} bytes for a 20000-byte format");
}

#[test]
fn document_level_functions_are_available() {
    let o = run(
        "event.value = double(getField('qty').value);",
        &Event::field("Calculate", "total", ""),
        &doc(),
        &fields(),
        &["function double(x) { return x * 2; }".into()],
        Limits::default(),
    );
    assert_eq!(o.value, "8");
}

/// #3940: a document script that throws after defining a helper (here calling an Acrobat method
/// PdfCraft lacks) still leaves the helper, and the later scripts, to the field script.
#[test]
fn a_failing_document_script_does_not_stop_the_field_script() {
    let docs = [
        "function double(x) { return x * 2; }\nthis.getField('qty').buttonSetIcon(null);\nvar after = 1;".to_string(),
        "function plus(x) { return x + 1; }".to_string(),
        "this is not javascript".to_string(),
    ];
    let o = run(
        "event.value = plus(double(getField('qty').value));",
        &Event::field("Calculate", "total", ""),
        &doc(),
        &fields(),
        &docs,
        Limits::default(),
    );
    assert_eq!((o.error.as_deref(), o.value.as_str()), (None, "9"));
    assert_eq!(o.doc_errors.len(), 2, "{:?}", o.doc_errors);
    assert!(o.doc_errors[0].starts_with("document script 1: TypeError"), "{:?}", o.doc_errors);
    assert!(o.doc_errors[1].starts_with("document script 3: SyntaxError"), "{:?}", o.doc_errors);
    // The failing script stopped where it failed.
    let o = run("event.value = typeof after;", &Event::field("Calculate", "total", ""), &doc(), &fields(), &docs, Limits::default());
    assert_eq!(o.value, "undefined");
    // Working document scripts report nothing.
    assert!(go("event.value = 1;", &Event::field("Calculate", "total", "")).doc_errors.is_empty());
}

/// A document script refused before running (too long, or nested too deeply to run safely) is
/// skipped like one that throws: never run, reported in its place, the rest still run.
#[test]
fn a_document_script_too_big_to_run_is_skipped_and_reported() {
    let docs = [
        "this.getField('qty').buttonSetIcon(null);".to_string(),
        format!("var big = 1{};", "+1".repeat(MAX_SCRIPT_BYTES / 2)),
        "function double(x) { return x * 2; }".to_string(),
        format!("var deep = {}1{};", "(".repeat(10_000), ")".repeat(10_000)),
    ];
    let o = run(
        "event.value = double(getField('qty').value) + typeof big;",
        &Event::field("Calculate", "total", ""),
        &doc(),
        &fields(),
        &docs,
        Limits::default(),
    );
    assert_eq!((o.error.as_deref(), o.value.as_str()), (None, "8undefined"));
    let places: Vec<&str> = o.doc_errors.iter().map(|e| e.split(':').next().unwrap_or_default()).collect();
    assert_eq!(places, ["document script 1", "document script 2", "document script 4"], "{:?}", o.doc_errors);
    assert!(o.doc_errors[1].contains("too long") && o.doc_errors[2].contains("nested too deeply"), "{:?}", o.doc_errors);
    // The field script's own limits still refuse it outright.
    let o = run(&format!("1{}", "+1".repeat(MAX_SCRIPT_BYTES)), &Event::field("Calculate", "total", ""), &doc(), &fields(), &docs, Limits::default());
    assert!(o.error.is_some_and(|e| e.contains("too long")) && o.doc_errors.is_empty());
}

#[test]
fn errors_and_runaway_scripts_are_contained() {
    let o = go("event.value = nosuch.thing;", &Event::field("Calculate", "total", "keep"));
    assert!(o.error.is_some());
    let o = run("while (true) {}", &Event::doc("Open"), &doc(), &fields(), &[], Limits { loop_iterations: 10_000, recursion: 64 });
    assert!(o.error.is_some(), "the loop limit stops it");
    let o = go("function f() { return f(); } f();", &Event::doc("Open"));
    assert!(o.error.is_some(), "the recursion limit stops it");
    let o = go("getField('nope').value", &Event::doc("Open"));
    assert!(o.error.as_deref().unwrap_or("").contains("null") || o.error.is_some());
}

#[test]
fn the_sandbox_has_no_host_access() {
    let o = go(
        "event.value = [typeof require, typeof process, typeof fetch, typeof XMLHttpRequest, typeof importScripts].join(',');",
        &Event::doc("Open"),
    );
    assert_eq!(o.value, "undefined,undefined,undefined,undefined,undefined");
}

/// Hostile nesting used to overflow the stack in boa's parser and compiler, aborting the app
/// (about 100 nested parentheses were enough on a 2 MiB stack).
#[test]
fn deeply_nested_scripts_fail_instead_of_crashing() {
    let n = 100_000;
    let hostile = [
        format!("event.value = {}1{};", "(".repeat(n), ")".repeat(n)),
        format!("var a = {}1{};", "[".repeat(n), "]".repeat(n)),
        format!("{}{}", "{".repeat(n), "}".repeat(n)),
        format!("var a = {}1;", "!".repeat(n)),
        format!("var a = {}1;", "- ".repeat(n)),
        format!("var a = {}1;", "1?1:".repeat(n)),
        format!("var f = {}1;", "a=>".repeat(n)),
    ];
    for s in &hostile {
        let o = go(s, &Event::doc("Open"));
        assert!(o.error.is_some(), "{}…", &s[..20]);
    }
    // A hostile document-level script is refused too: it never runs, and is reported, while
    // the field script still does (#3940).
    let o = run("event.value = 'ran';", &Event::field("Calculate", "a", ""), &doc(), &fields(), &[hostile[0].clone()], Limits::default());
    assert_eq!((o.error, o.value.as_str()), (None, "ran"));
    assert!(o.doc_errors.len() == 1 && o.doc_errors[0].contains("nested too deeply"), "{:?}", o.doc_errors);
}

/// Ordinary nesting below the guard's limits runs, and brackets in strings and comments don't
/// count, however many there are.
#[test]
fn ordinary_nesting_still_runs() {
    let n = 40;
    let s = format!("event.value = {}1{} + [[[2]]][0][0][0] + (1 ? 2 : 3);", "(".repeat(n), ")".repeat(n));
    let o = go(&s, &Event::field("Calculate", "a", ""));
    assert_eq!(o.error, None);
    assert_eq!(o.value, "5");
    let s = format!("// {}\n/* {} */ event.value = '{}'.length;", "(".repeat(1000), "{".repeat(1000), "[".repeat(1000));
    assert_eq!(go(&s, &Event::field("Calculate", "a", "")).value, "1000");
}

/// The reported #5079 reproduction: a regex literal whose body holds a quote (`/'/`) must not
/// hide the brackets that follow it from the nesting guard. The old scan read `'` as the start
/// of a string, so every `(` after `/'/` on the line was skipped; boa's unbounded recursive
/// parser then overflowed the script thread's stack (the console's `js_run` path, on the
/// `pdfcraft-js` thread) and aborted the app. With that scan, 200 brackets fail this assertion
/// cleanly (boa reports a SyntaxError) and 64,000, the issue's file, overflow the stack.
#[test]
fn a_quote_in_a_regex_cannot_hide_nesting_from_the_guard() {
    for n in [200, 64_000] {
        let s = format!("event.value = /'/ {}1;", "(".repeat(n));
        let o = go(&s, &Event::field("Calculate", "a", ""));
        assert!(o.error.as_deref().is_some_and(|e| e.contains("nested too deeply")), "{n}: {:?}", o.error);
    }
}

/// A quote in a regex character class, with the real nesting after it, is refused, while
/// ordinary string and regex literals still run, strings of brackets of any length among them.
#[test]
fn nesting_guard_counts_brackets_hidden_by_a_regex_quote() {
    let hidden = format!("var r = /['\"]/; event.value = {}1{}; event.value = 'ok';", "(".repeat(65), ")".repeat(65));
    assert!(super::run::refuse(&hidden).is_some_and(|e| e.contains("nested too deeply")), "the regex quote must not hide parser nesting");

    let o = go("event.value = '()[]{}'.length;", &Event::field("Calculate", "a", ""));
    assert_eq!((o.error, o.value.as_str()), (None, "6"));
    let o = go("var r = /['\"]/; event.value = r.test(\"'\") ? 1 : 0;", &Event::field("Calculate", "a", ""));
    assert_eq!((o.error, o.value.as_str()), (None, "1"));
    for n in [64, 65, 10_000] {
        let o = go(&format!("event.value = '{}'.length;", "(".repeat(n)), &Event::field("Calculate", "a", ""));
        assert_eq!((o.error, o.value), (None, n.to_string()));
    }
}

/// A script that nests one level deeper on each line, behind a quote inside a regular
/// expression: `x=` followed by lines of `(/"/,"))))",` (#5079, after the first fix). A scan
/// that reads the regex's quote as the start of a string is out of phase with the real strings
/// from there on: it reads `"/,"` as a string and the closing brackets in the real string
/// `"))))"` as code, so on every line its depth falls back to 0 while boa's grows by one. 5,000
/// lines are 65 KB, under the size limit, and nest 5,000 deep. The same with `'`, and with
/// template text, which that scan didn't skip at all, is refused too. As deep as the limit,
/// closed properly, is ordinary code and runs.
#[test]
fn a_quote_in_a_regex_cannot_put_the_guard_out_of_phase() {
    use super::nesting::MAX_BRACKET_DEPTH;
    for q in ["\"", "'", "`"] {
        let line = format!("(/{q}/,{q}))))){q},\n");
        for n in [MAX_BRACKET_DEPTH + 1, 5_000] {
            let s = format!("x={}", line.repeat(n));
            assert!(s.len() <= super::MAX_SCRIPT_BYTES);
            assert!(super::run::refuse(&s).is_some_and(|e| e.contains("nested too deeply")), "{q} x {n}");
        }
        // The real strings alone, with no regex in front.
        let s = format!("x={}", format!("({q}))))){q},").repeat(MAX_BRACKET_DEPTH + 1));
        assert!(super::run::refuse(&s).is_some_and(|e| e.contains("nested too deeply")), "{q} without the regex");

        let n = MAX_BRACKET_DEPTH;
        let s = format!("var x={}0{};\nevent.value = x;", line.repeat(n), ")".repeat(n));
        let o = go(&s, &Event::field("Calculate", "a", ""));
        assert_eq!((o.error, o.value.as_str()), (None, "0"), "{q}");
    }
}

/// Template substitutions nest like brackets, and template text, comments and regular
/// expressions full of brackets, quotes and slashes still run.
#[test]
fn nesting_guard_reads_templates_regexes_and_comments() {
    use super::nesting::MAX_BRACKET_DEPTH;
    let nested = |n: usize| (0..n).fold("1".to_string(), |s, _| format!("`${{{s}}}`"));
    let o = go(&format!("event.value = {};", nested(10)), &Event::field("Calculate", "a", ""));
    assert_eq!((o.error, o.value.as_str()), (None, "1"));
    assert!(super::run::refuse(&nested(MAX_BRACKET_DEPTH + 1)).is_some_and(|e| e.contains("nested too deeply")));

    let s = [
        "var r = /[(\\[{'\"`/]+/g, s = \"a(b[c{d'e`f/g\";",
        "var t = `((( [[[ {{{ ' \" / ${s.replace(r, '')} ${'}'} )`;",
        "var u = /\\(/.source + /[)]/.source + /(a)(?:b)/.source + /a{2}/.source;",
        "// a comment with ((( and ' and \"",
        "/* another with [[[ and ` and / */",
        "var v = 10 / 2 / 5, w = (10 / 2) / 5, z = 1; z--> 0; <!-- an old-style comment (((",
        "event.value = [t.length, u, v, w].join(' ');",
    ]
    .join("\n");
    let o = go(&s, &Event::field("Calculate", "a", ""));
    assert_eq!((o.error, o.value.as_str()), (None, "29 \\([)](a)(?:b)a{2} 1 1"));
}

/// A leading `#!` line is a comment: brackets in it don't count, while nesting on the lines
/// after it still does.
#[test]
fn a_hashbang_line_is_read_as_a_comment() {
    use super::nesting::MAX_BRACKET_DEPTH;
    let s = format!("#!{}\nevent.value = 1;", "(".repeat(MAX_BRACKET_DEPTH + 1));
    let o = go(&s, &Event::field("Calculate", "a", ""));
    assert_eq!((o.error, o.value.as_str()), (None, "1"));
    let n = MAX_BRACKET_DEPTH + 1;
    let s = format!("#!\nevent.value = {}1{};", "(".repeat(n), ")".repeat(n));
    assert!(super::run::refuse(&s).is_some_and(|e| e.contains("nested too deeply")));
}

/// Divisions don't add up to a refusal: a form's calculation rounds with `/` many times over,
/// and on one long line, and each `/` could start a regular expression as far as the scan
/// knows. The reading as a regular expression is dropped where boa would reject it.
#[test]
fn divisions_do_not_add_up_to_a_refusal() {
    let s = format!("var a = 7, b = 2, x = 0;\n{}event.value = x;", "x = Math.round(a / b * 100) / 100; x = (a / b) / (b / b);\n".repeat(500));
    assert!(s.len() <= super::MAX_SCRIPT_BYTES);
    let o = go(&s, &Event::field("Calculate", "a", ""));
    assert_eq!((o.error, o.value.as_str()), (None, "3.5"));
    let s = format!("event.value = 1{};", "/1".repeat(2_000));
    let o = go(&s, &Event::field("Calculate", "a", ""));
    assert_eq!((o.error, o.value.as_str()), (None, "1"));
}

/// What the guard's reading assumes boa does: a string or regular expression can't run into a
/// line break, and a regular expression's groups must match, all as syntax errors when boa
/// reads the script. The guard drops a reading at those points; if boa ever accepted one of
/// these, that reading could be boa's, and the guard would have to keep it.
#[test]
fn boa_rejects_what_the_nesting_guard_drops() {
    for s in ["var r = /)/;", "var r = /(/;", "var r = /a)(b/;", "var r = /a\n/;", "var r = /a\\\n/;", "var s = 'a\nb';", "var s = \"a\rb\";"] {
        // Rejected while boa reads the script, before the line in front of it runs.
        let o = go(&format!("console.println('ran');\n{s}"), &Event::field("Calculate", "a", ""));
        assert!(o.error.as_deref().is_some_and(|e| !e.contains("nested too deeply")), "{s:?}: {:?}", o.error);
        assert!(o.console.is_empty(), "{s:?} was rejected only when it ran: {:?}", o.console);
    }
    for s in ["var r = /[(]/;", "var r = /\\)/;", "var r = /[)]/;", "var s = 'a\\\nb';", "var s = 'a\u{2028}b';"] {
        let o = go(s, &Event::field("Calculate", "a", ""));
        assert_eq!(o.error, None, "{s:?}");
    }
}

/// The guard's three limits sit exactly where documented: 64 nested brackets, a run of 64
/// prefix operators and 4,096 conditionals pass, and one more of each is refused.
#[test]
fn nesting_guard_limits_brackets_prefixes_and_conditionals_separately() {
    assert_eq!(super::run::refuse(&format!("{}1{}", "(".repeat(64), ")".repeat(64))), None);
    assert!(super::run::refuse(&format!("{}1{}", "(".repeat(65), ")".repeat(65))).is_some());

    assert_eq!(super::run::refuse(&format!("{}1", "!".repeat(64))), None);
    assert!(super::run::refuse(&format!("{}1", "!".repeat(65))).is_some());

    assert_eq!(super::run::refuse(&"?".repeat(4096)), None);
    assert!(super::run::refuse(&"?".repeat(4097)).is_some());
}

/// Closing brackets inside a comment don't cancel real nesting (#5079): 1,000 groups of 50
/// opening brackets, each followed by a block comment holding 50 closing ones, nest 50,000 deep
/// for the parser, and the guard refuses the script before boa parses it.
#[test]
fn closing_brackets_in_comments_do_not_cancel_nesting() {
    let group = format!("{}/*{}*/", "(".repeat(50), ")".repeat(50));
    let s = group.repeat(1000);
    assert_eq!(super::run::refuse(&s).as_deref(), Some("the script is nested too deeply to run safely"));
}

/// Code built from strings at run time would reach the parser without the size and nesting
/// checks the script itself passed, so `eval` and the `Function` constructors refuse it.
#[test]
fn scripts_cannot_compile_code_from_strings() {
    for s in [
        "event.value = eval('1 + 1');",
        "event.value = (0, eval)('1 + 1');",
        "event.value = new Function('return 2')();",
        "event.value = Function('a', 'return a')(2);",
        "event.value = (function* () {}).constructor('yield 2')().next().value;",
        "event.value = new Array(1001).join('(') + '1' + new Array(1001).join(')'); event.value = eval(event.value);",
    ] {
        let o = go(s, &Event::field("Calculate", "a", ""));
        assert!(o.error.as_deref().is_some_and(|e| e.contains("compile code from strings")), "{s}: {o:?}");
    }
}

/// Scripts run on a shared field snapshot without changing it: a script's writes and a failed
/// script's partial writes stay in its own result, and its globals don't reach the next script.
#[test]
fn shared_field_snapshots_isolate_writes_errors_and_script_globals() {
    let initial = Arc::new(fields());
    let before = initial.as_ref().clone();
    let event = Event::field("Calculate", "total", "");
    let write = run_shared(
        "var scriptLocal = 1; getField('qty').value = 9; getField('agree').checkThisBox(0, true); event.value = getField('qty').value;",
        &event,
        &doc(),
        Arc::clone(&initial),
        &[],
        Limits::default(),
    );
    assert_eq!(write.error, None);
    assert_eq!(write.value, "9");
    assert_eq!(write.changed.iter().find(|f| f.name == "qty").unwrap().value, ["9"]);
    assert_eq!(write.changed.iter().find(|f| f.name == "agree").unwrap().value, ["Yes"]);
    assert_eq!(*initial, before, "script writes cannot mutate the caller's snapshot");
    let failed = run_shared("getField('qty').value = 99; throw new Error('rejected');", &event, &doc(), Arc::clone(&initial), &[], Limits::default());
    assert!(failed.error.is_some());
    assert_eq!(*initial, before, "an exception cannot leak partial writes into the initial snapshot");
    let read = run_shared(
        "event.value = typeof scriptLocal + ':' + getField('qty').value + ':' + getField('agree').isBoxChecked(0);",
        &event,
        &doc(),
        initial,
        &[],
        Limits::default(),
    );
    assert_eq!(read.error, None);
    assert_eq!(read.value, "undefined:4:false");
    assert!(read.changed.is_empty());
}

mod data_objects {
    use super::*;

    /// `exportDataObject`, as a document method or a bare global, asks to open the named attached
    /// file when `nLaunch` is 1 or 2 and to save it otherwise; without `cName` it is an error.
    #[test]
    fn export_data_object_asks_to_open_or_save_an_attached_file() {
        let o = go(
            "this.exportDataObject({cName: 'Guide.pdf', nLaunch: 2}); exportDataObject('notes.txt'); \
             this.exportDataObject({cName: 'form.pdf', nLaunch: 1});",
            &Event::field("Mouse Up", "total", ""),
        );
        assert_eq!(o.error, None);
        assert_eq!(
            o.requests,
            [
                Request::OpenAttachment { name: "Guide.pdf".into(), open: true },
                Request::OpenAttachment { name: "notes.txt".into(), open: false },
                Request::OpenAttachment { name: "form.pdf".into(), open: true },
            ]
        );
        let o = go("this.exportDataObject({nLaunch: 2})", &Event::field("Mouse Up", "total", ""));
        assert!(o.error.as_deref().is_some_and(|e| e.contains("cName")), "{:?}", o.error);
        assert!(o.requests.is_empty());
    }

    /// Only `nLaunch` 1 and 2 open the file: other values (1.5, 3, a huge number) save it, as the
    /// default 0 does.
    #[test]
    fn export_data_object_opens_only_for_n_launch_1_and_2() {
        for launch in ["1.5", "3", "1e9", "-1"] {
            let o = go(&format!("this.exportDataObject({{cName: 'Guide.pdf', nLaunch: {launch}}});"), &Event::field("Mouse Up", "total", ""));
            assert_eq!(o.requests, [Request::OpenAttachment { name: "Guide.pdf".into(), open: false }], "nLaunch {launch}");
        }
    }
}

mod runtime_highlight {
    use super::*;

    /// `app.runtimeHighlight` in AcroForm scripts reads the viewer's setting, and setting it asks
    /// for the change once and reads back the new value.
    #[test]
    fn app_runtime_highlight_reads_the_viewers_setting_and_asks_to_change_it() {
        let ev = Event::field("Calculate", "total", "");
        let on = DocInfo { runtime_highlight: true, ..doc() };
        let o = run("event.value = String(app.runtimeHighlight);", &ev, &on, &fields(), &[], Limits::default());
        assert_eq!((o.value.as_str(), o.requests.len()), ("true", 0));
        let o = go("var was = app.runtimeHighlight; app.runtimeHighlight = true; event.value = was + ',' + app.runtimeHighlight;", &ev);
        assert_eq!(o.error, None);
        assert_eq!(o.value, "false,true", "the script reads back what it set");
        assert_eq!(o.requests, vec![Request::Highlight(true)]);
        // A script that toggles it over and over asks once, for where it ended.
        let o = go("for (var i = 0; i < 5001; i++) { app.runtimeHighlight = !app.runtimeHighlight; }", &ev);
        assert_eq!(o.error, None);
        assert_eq!(o.requests, vec![Request::Highlight(true)], "one request, the last setting");
        // Past the request cap the request is dropped, and the script goes on reading the
        // setting the viewer has.
        let full = format!(
            "for (var i = 0; i < {}; i++) app.execMenuItem('Print'); app.runtimeHighlight = true; event.value = String(app.runtimeHighlight);",
            crate::MAX_EFFECTS
        );
        let o = go(&full, &ev);
        assert_eq!(o.error, None);
        assert_eq!(o.value, "false", "the dropped request changed nothing");
        assert!(!o.requests.iter().any(|r| matches!(r, Request::Highlight(_))));
    }

    #[test]
    fn dropped_zoom_request_does_not_change_the_script_value() {
        let document = DocInfo { zoom: 100.0, ..doc() };
        let script = format!("for (var i = 0; i < {}; i++) app.execMenuItem('Print'); this.zoom = 200; this.zoom;", crate::MAX_EFFECTS);
        let out = run(&script, &Event::doc("Console"), &document, &[], &[], Limits::default());
        assert_eq!(out.error, None);
        assert_eq!(out.result.as_deref(), Some("100"));
    }
}

mod scand {
    use super::*;

    /// Runs `util.scand(format, text)` for each case and checks the date it gives, written as
    /// `yyyy-mm-dd HH:MM:ss`, or `null`.
    fn assert_scand(cases: &[(&str, &str, &str)]) {
        let list: Vec<String> = cases.iter().map(|(f, t, _)| format!("['{f}', '{t}']")).collect();
        let script = format!(
            "event.value = [{}].map(function (c) {{ var d = util.scand(c[0], c[1]); \
             return d === null ? 'null' : util.printd('yyyy-mm-dd HH:MM:ss', d); }}).join('|');",
            list.join(", ")
        );
        let o = go(&script, &Event::field("Calculate", "total", ""));
        assert_eq!(o.error, None);
        let got: Vec<&str> = o.value.split('|').collect();
        assert_eq!(got.len(), cases.len());
        for ((f, t, want), got) in cases.iter().zip(got) {
            assert_eq!(got, *want, "util.scand('{f}', '{t}')");
        }
    }

    // The cases below are another viewer's answers, observed black-box with a synthetic file.

    /// Any separator may come between fields, whether the format has that one, another or none,
    /// but a text with a space or a letter before or after the date reads nothing.
    #[test]
    fn scand_allows_separators_between_fields_but_nothing_before_or_after_them() {
        assert_scand(&[
            ("yyyymmdd", "20261018", "2026-10-18 00:00:00"),
            ("yyyymmdd", "2026-10-18", "2026-10-18 00:00:00"),
            ("yyyymmdd", "2026 10 18", "2026-10-18 00:00:00"),
            ("mm/dd/yyyy", "10/18/2026", "2026-10-18 00:00:00"),
            ("mm/dd/yyyy", "10-18-2026", "2026-10-18 00:00:00"),
            ("yyyymmdd", " 20261018 ", "null"),
            ("yyyymmdd", "20261018x", "null"),
            ("yyyymmdd", "x20261018", "null"),
        ]);
    }

    /// Digits typed together fill the joined fields with exactly as many digits as each field has
    /// letters, so a run of any other length reads nothing.
    #[test]
    fn scand_splits_digits_typed_together_by_the_formats_letter_counts() {
        assert_scand(&[
            ("yyyymmdd", "261018", "null"),
            ("yyyymmdd", "2026118", "null"),
            ("yyyymmdd", "202610181", "null"),
            ("yymmdd", "20261018", "null"),
            ("yyyymdd", "2026118", "2026-01-18 00:00:00"),
            ("yyyymmd", "2026118", "2026-11-08 00:00:00"),
            ("yyyymd", "2026118", "null"),
            ("yyyymd", "202618", "2026-01-08 00:00:00"),
            ("yyyymd", "20261018", "null"),
            ("yymd", "2618", "2026-01-08 00:00:00"),
            ("yymd", "261018", "null"),
        ]);
    }

    /// A month past 12, a day past the month's end and February 29 outside a leap year are
    /// refused, while a month or day of 0 is read as 1.
    #[test]
    fn scand_refuses_impossible_dates_and_reads_a_zero_month_or_day_as_1() {
        assert_scand(&[
            ("yyyymmdd", "20261318", "null"),
            ("yyyymmdd", "20260230", "null"),
            ("yyyymmdd", "20260229", "null"),
            ("yyyymmdd", "20240229", "2024-02-29 00:00:00"),
            ("mm/dd/yyyy", "13/45/2026", "null"),
            ("yyyymmdd", "20260018", "2026-01-18 00:00:00"),
            ("yyyymmdd", "20261000", "2026-10-01 00:00:00"),
        ]);
    }

    /// A field typed by itself may have one or two digits, but a `yyyy` year needs four; `yy` reads
    /// as 1950–2049; month names may be full or three letters in any case; weekday names are read.
    #[test]
    fn scand_reads_lone_fields_two_digit_years_and_month_and_weekday_names() {
        assert_scand(&[
            ("mm/dd/yyyy", "1/5/2026", "2026-01-05 00:00:00"),
            ("m/d/yyyy", "1/5/2026", "2026-01-05 00:00:00"),
            ("m/d/yyyy", "01/05/2026", "2026-01-05 00:00:00"),
            ("m/d/yy", "1/5/26", "2026-01-05 00:00:00"),
            ("mm/dd/yyyy", "10/18/26", "null"),
            ("yyyy/mm/dd", "26/10/18", "null"),
            ("yymmdd", "261018", "2026-10-18 00:00:00"),
            ("yymmdd", "491018", "2049-10-18 00:00:00"),
            ("yymmdd", "501018", "1950-10-18 00:00:00"),
            ("mmm d, yyyy", "Oct 18, 2026", "2026-10-18 00:00:00"),
            ("mmm d, yyyy", "October 18, 2026", "2026-10-18 00:00:00"),
            ("mmm d, yyyy", "oct 18, 2026", "2026-10-18 00:00:00"),
            ("mmmm d, yyyy", "Oct 18, 2026", "2026-10-18 00:00:00"),
            ("mmmm d, yyyy", "October 18, 2026", "2026-10-18 00:00:00"),
            ("dd-mmm-yyyy", "18-Oct-2026", "2026-10-18 00:00:00"),
            ("dddd, mmmm d, yyyy", "Sunday, October 18, 2026", "2026-10-18 00:00:00"),
        ]);
    }

    /// A time is read along with a date, but a format with only time fields reads nothing.
    #[test]
    fn scand_reads_a_time_only_with_a_date() {
        assert_scand(&[
            ("mm/dd/yyyy HH:MM:ss", "10/18/2026 21:07:05", "2026-10-18 21:07:05"),
            ("HH:MM", "09:07", "null"),
            ("HH:MM", "9:07", "null"),
            ("h:MM tt", "9:07 pm", "null"),
            ("h:MM tt", "9:07 am", "null"),
            ("h:MM tt", "12:07 am", "null"),
            ("h:MM tt", "9:07pm", "null"),
        ]);
    }

    /// An empty text reads as today at noon, and a text that is not a string (a number, or none
    /// at all) reads nothing.
    #[test]
    fn scand_reads_only_text_and_an_empty_text_is_today_at_noon() {
        let o = go(
            "var d = util.scand('yyyymmdd', ''), n = new Date(); \
             event.value = [d.toDateString() == n.toDateString(), d.getHours(), d.getMinutes(), d.getSeconds(), \
             util.scand('yyyymmdd', 20261018), util.scand(), util.scand('yyyymmdd')].join('|');",
            &Event::field("Calculate", "total", ""),
        );
        assert_eq!(o.error, None);
        assert_eq!(o.value, "true|12|0|0|||");
    }

    // Not observed: the choices made where the other viewer wasn't asked.

    /// A year left out is this year, `h:MM tt` reads a 12-hour time and refuses hours it cannot
    /// have, and a letter the format writes must be typed there.
    #[test]
    fn scand_takes_this_year_when_none_is_given_and_reads_12_hour_times_and_written_letters() {
        assert_scand(&[
            ("mm/dd/yyyy h:MM tt", "10/18/2026 9:07 pm", "2026-10-18 21:07:00"),
            ("mm/dd/yyyy h:MM tt", "10/18/2026 12:07 AM", "2026-10-18 00:07:00"),
            ("mm/dd/yyyy h:MM tt", "10/18/2026 13:07 pm", "null"),
            ("mm/dd/yyyy HH:MM", "10/18/2026 24:00", "null"),
            ("yyyy-mm-ddTHH:MM", "2026-10-18T21:07", "2026-10-18 21:07:00"),
            ("yyyy-mm-ddTHH:MM", "2026-10-18X21:07", "null"),
        ]);
        let o = go(
            "var d = util.scand('mm/dd', '10/18'); event.value = [d.getFullYear() == new Date().getFullYear(), d.getMonth(), d.getDate()].join('|');",
            &Event::field("Calculate", "total", ""),
        );
        assert_eq!(o.error, None);
        assert_eq!(o.value, "true|9|18");
    }

    /// A format of 50,000 literal letters and one of 100,000 fields, with texts to match, are read
    /// in linear time. The limit is generous so a loaded runner passes (it also covers starting
    /// the engine and building the strings); a quadratic scan of inputs this size takes minutes.
    #[test]
    fn scand_reads_long_formats_and_texts_in_linear_time() {
        // Scripts can pass anything; native code isn't bounded by the loop limit.
        let started = std::time::Instant::now();
        let o = go(
            "var x = new Array(50001).join('x'), md = new Array(50001).join('md'), ones = new Array(100000).join('1 ') + '1'; \
             event.value = [util.scand(x + 'yyyy', x + '2026') !== null, util.scand('yyyy' + md, '2026 ' + ones) !== null].join('|');",
            &Event::field("Calculate", "total", ""),
        );
        assert_eq!(o.error, None);
        assert_eq!(o.value, "true|true");
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "{:?}", started.elapsed());
    }

    /// A date check forms run on leaving a date field tries six formats with `util.scand` and
    /// writes the first that reads the text back as `yyyymmdd`, or reports an invalid date.
    #[test]
    fn date_checks_read_typed_dates_with_util_scand() {
        // The check a form runs when a date field is left: the first of six formats that reads
        // the typed text, written back as yyyymmdd; or an invalid date. Results as another viewer gives them.
        let check = |typed: &str| {
            let script = format!(
                "var six = ['yyyymmdd', 'yymmdd', 'yyyymdd', 'yyyymmd', 'yyyymd', 'yymd'], out = 'invalid'; \
                 for (var i = 0; i < six.length; i++) {{ var d = util.scand(six[i], '{typed}'); \
                 if (d !== null) {{ out = util.printd('yyyymmdd', d); break; }} }} event.value = out;"
            );
            go(&script, &Event::field("Calculate", "total", ""))
        };
        for (typed, want) in [
            ("20261018", "20261018"),
            ("261018", "20261018"),
            ("2026118", "20260118"),
            ("202618", "20260108"),
            ("2618", "20260108"),
            ("2026-10-18", "20261018"),
            ("20261318", "invalid"),
            ("20260230", "invalid"),
        ] {
            let o = check(typed);
            assert_eq!(o.error, None, "{typed}: {o:?}");
            assert_eq!(o.value, want, "{typed}");
        }
    }
}

mod menu_items {
    use super::*;

    /// Every side panel has a fixed id in automation output.
    #[test]
    fn each_panel_has_a_fixed_id_for_automation() {
        let ids = [Panel::Bookmarks, Panel::Pages, Panel::Attachments, Panel::Signatures, Panel::Layers].map(Panel::id);
        assert_eq!(ids, ["bookmarks", "pages", "attachments", "signatures", "layers"]);
    }

    /// Each side panel item, Print and SaveAs make their request, in order; an unknown item
    /// makes none and is not an error.
    #[test]
    fn exec_menu_item_shows_side_panels_prints_and_saves() {
        let o = go(
            "app.execMenuItem('ShowHideFileAttachment'); app.execMenuItem('ShowHideBookmarks'); app.execMenuItem('ShowHideThumbnails'); \
             app.execMenuItem('ShowHideSignatures'); app.execMenuItem('ShowHideOptCont'); app.execMenuItem('Print'); \
             app.execMenuItem('SaveAs'); app.execMenuItem('NoSuchItem');",
            &Event::field("Mouse Up", "total", ""),
        );
        assert_eq!(o.error, None);
        assert_eq!(
            o.requests,
            [
                Request::ShowPanel(Panel::Attachments),
                Request::ShowPanel(Panel::Bookmarks),
                Request::ShowPanel(Panel::Pages),
                Request::ShowPanel(Panel::Signatures),
                Request::ShowPanel(Panel::Layers),
                Request::Print,
                Request::SaveAs,
            ]
        );
    }
}

/// The check XFA forms run on opening: without both globals, or with a version below 2.8, it
/// alerts that the viewer can't show the form.
const XFA_CHECK: &str = "if (typeof(xfa_installed) == 'undefined' || typeof(xfa_version) == 'undefined' || xfa_version < 2.8) app.alert('old viewer'); \
                         event.value = typeof xfa_installed + ' ' + typeof xfa_version + ' ' + xfa_version;";

/// A form sees `xfa_version` but no `xfa_installed` (mPDF runs no XFA), so the check alerts.
#[test]
fn a_plain_form_sees_the_xfa_version_but_not_installed() {
    let o = go(XFA_CHECK, &Event::doc("Open"));
    assert_eq!(o.error, None);
    assert_eq!(o.value, "undefined number 3.5");
    assert_eq!(o.alerts, [Message::plain("old viewer")]);
}

/// A document with a hidden template `More` and a visible named page `Cover` (#1429).
fn templated() -> DocInfo {
    DocInfo { templates: vec![("More".into(), true), ("Cover".into(), false)], ..doc() }
}

fn run_templated(script: &str) -> Outcome {
    run(script, &Event::field("Mouse Up", "agree", ""), &templated(), &fields(), &[], Limits::default())
}

#[test]
fn templates_are_listed_and_found_by_name() {
    let o = run_templated(
        "var t = this.getTemplate('More'); \
         console.println(this.templates.length + ' ' + this.templates[1].name + ' ' + t.name + ' ' + t.hidden + ' ' + this.getTemplate('Cover').hidden + ' ' + this.getTemplate('Nope'));",
    );
    assert_eq!(o.error, None);
    assert_eq!(o.console, ["2 Cover More true false null"]);
}

#[test]
fn spawn_asks_for_a_page_from_the_template() {
    let o = run_templated("getTemplate('More').spawn(2, false, false);");
    assert_eq!(o.requests, [Request::SpawnTemplate { name: "More".into(), page: 2, rename: false, overlay: false }]);
    // As in Acrobat: page 0, renamed and laid over unless asked otherwise.
    let o = run_templated("getTemplate('More').spawn();");
    assert_eq!(o.requests, [Request::SpawnTemplate { name: "More".into(), page: 0, rename: true, overlay: true }]);
    // The arguments by name.
    let o = run_templated("getTemplate('More').spawn({ nPage: 1, bOverlay: false });");
    assert_eq!(o.requests, [Request::SpawnTemplate { name: "More".into(), page: 1, rename: true, overlay: false }]);
}

#[test]
fn spawn_page_from_template_takes_its_arguments_both_ways() {
    let o = run_templated("this.spawnPageFromTemplate('More', 3, false, false);");
    assert_eq!(o.requests, [Request::SpawnTemplate { name: "More".into(), page: 3, rename: false, overlay: false }]);
    let o = run_templated("this.spawnPageFromTemplate({ cTemplate: 'More', nPage: 1, bRename: false, bOverlay: false });");
    assert_eq!(o.requests, [Request::SpawnTemplate { name: "More".into(), page: 1, rename: false, overlay: false }]);
    let o = run_templated("this.spawnPageFromTemplate('Nope', 1);");
    assert!(o.error.as_deref().is_some_and(|e| e.contains("Nope")), "{o:?}");
    assert!(o.requests.is_empty());
}

#[test]
fn hiding_and_showing_a_template_is_asked_for() {
    let o = run_templated("var t = getTemplate('More'); t.hidden = false;");
    assert_eq!(o.requests, [Request::SetTemplateHidden { name: "More".into(), hidden: false }]);
}

/// [`templated`] with two pages, the second the visible `Cover`, and the pages of both
/// templates known: the hidden `More` is 50 by 60 and turned, and the run may change the pages.
fn paged() -> DocInfo {
    let boxes = |w: f64, h: f64| [[0.0, 0.0, w, h]; 5];
    let media = |w: f64, h: f64| [Some([0.0, 0.0, w, h]), None, None, None, None];
    DocInfo {
        num_pages: 2,
        page_boxes: vec![boxes(200.0, 300.0), boxes(210.0, 310.0)],
        page_rotations: vec![0, 0],
        template_pages: vec![
            Some(crate::TemplatePage { page: 5, at: None, written: media(50.0, 60.0), rotation: 90 }),
            Some(crate::TemplatePage { page: 4, at: Some(1), written: media(210.0, 310.0), rotation: 0 }),
        ],
        template_edits: 3,
        ..templated()
    }
}

/// What a script reads of the pages after each thing it does to them.
fn pages_seen(doc: &DocInfo, steps: &str) -> String {
    let see = "var seen = []; function see() { var w = []; for (var i = 0; i < numPages; i++) w.push(getPageBox('Media', i)[2]); seen.push(w.join(',') + '@' + pageNum); }";
    let script = format!("{see} {steps} console.println(seen.join(' '));");
    let o = run(&script, &Event::field("Mouse Up", "agree", ""), doc, &fields(), &[], Limits::default());
    assert_eq!(o.error, None);
    o.console.concat()
}

/// A request the document will carry out changes the pages the script reads at once: the count,
/// each page's box and the pages `pageNum` reaches. They used to stay as they were until the
/// script ended, so a script could not go to the page it had just added.
#[test]
fn the_pages_follow_the_template_requests_the_document_will_carry_out() {
    let more = "var more = getTemplate('More'), cover = getTemplate('Cover');";
    // Shown, the template's page goes last, as tall as it is wide once turned; the script goes to it.
    assert_eq!(pages_seen(&paged(), &format!("{more} see(); more.hidden = false; pageNum = 2; see();")), "200,210@0 200,210,60@2");
    // A copy goes where it was asked for, or last when that is past the end.
    assert_eq!(
        pages_seen(&paged(), &format!("{more} more.spawn(1, true, false); see(); cover.spawn(99, true, false); see();")),
        "200,60,210@0 200,60,210,210@0"
    );
    // Hidden, the page leaves from where it is, also after pages were added before it, and the
    // current page is held to the last.
    assert_eq!(
        pages_seen(&paged(), &format!("{more} pageNum = 1; more.spawn(0, true, false); pageNum = 2; cover.hidden = true; see();")),
        "60,200@1"
    );
    // Showing what is shown and hiding what is hidden change nothing, nor does an overlay.
    assert_eq!(pages_seen(&paged(), &format!("{more} cover.hidden = false; more.hidden = true; more.spawn(); see();")), "200,210@0");
    // The last page can't be hidden.
    let one = DocInfo { num_pages: 1, page_boxes: vec![[[0.0, 0.0, 210.0, 310.0]; 5]], page_rotations: vec![0], ..paged() };
    let mut one = one;
    one.template_pages[1].as_mut().unwrap().at = Some(0);
    assert_eq!(pages_seen(&one, &format!("{more} cover.hidden = true; see();")), "210@0");
}

/// A page with several names is shown and hidden under all of them, found by its object, and a
/// request the document refuses (the other list has one of the names for another page) changes
/// nothing the script reads.
#[test]
fn a_template_page_moves_under_every_name_it_has() {
    let mut doc = paged();
    let (more, cover) = (doc.template_pages[0].clone(), doc.template_pages[1].clone());
    doc.templates = vec![("Less".into(), true), ("More".into(), true), ("Cover".into(), false), ("Front".into(), false)];
    doc.template_pages = vec![more.clone(), more.clone(), cover.clone(), cover.clone()];
    doc.template_edits = 9;
    let read = "function hidden() { seen.push(['Less', 'More', 'Cover', 'Front'].map(function (n) { return getTemplate(n).hidden; }).join()); }";
    let steps = "hidden(); getTemplate('More').hidden = false; hidden(); see(); getTemplate('Front').hidden = true; hidden(); see(); \
        getTemplate('Less').hidden = false; getTemplate('Less').hidden = true; hidden(); see(); getTemplate('Cover').hidden = false; hidden();";
    assert_eq!(
        pages_seen(&doc, &format!("{read} {steps}")),
        "true,true,false,false false,false,false,false 200,210,60@0 false,false,true,true 200,60@0 true,true,true,true 200@0 true,true,false,false"
    );
    // `Cover` names the hidden page too: neither page takes the name from the other.
    doc.templates = vec![("Cover".into(), true), ("More".into(), true), ("Cover".into(), false), ("Front".into(), false)];
    let steps = "getTemplate('More').hidden = false; hidden(); getTemplate('Front').hidden = true; hidden(); see();";
    assert_eq!(pages_seen(&doc, &format!("{}{steps}", read.replace("'Less'", "'Cover'"))), "true,true,true,false true,true,true,false 200,210@0");
}

/// Only what the document will do is followed: nothing for a run that may not change the pages,
/// and nothing past the run's limit, though every request is still made.
#[test]
fn the_pages_stay_for_requests_the_document_will_refuse() {
    let steps = "var more = getTemplate('More'); more.hidden = false; more.spawn(0, true, false); pageNum = 3; see();";
    assert_eq!(pages_seen(&DocInfo { template_edits: 0, ..paged() }, steps), "200,210@1");
    // Three are carried out (the overlay is none of them), the fourth is not.
    let steps = "var more = getTemplate('More'); more.spawn(); for (var i = 0; i < 4; i++) more.spawn(0, true, false); see();";
    assert_eq!(pages_seen(&paged(), steps), "60,60,60,200,210@0");
    // A template whose page the document does not know adds none.
    let unknown = DocInfo { template_pages: vec![], ..paged() };
    assert_eq!(pages_seen(&unknown, "getTemplate('More').hidden = false; see();"), "200,210@0");
}

/// `Template.hidden` reads back what the document will have: the value the script set when the
/// document will show or hide the page, and the old one when it will not (a run that may not
/// change the pages, a request past the run's limit, the last page, a template whose page the
/// document does not know). It used to read back whatever was set, so a script that was
/// refused went on as if its page were there.
#[test]
fn template_hidden_reads_back_only_what_the_document_will_do() {
    let hidden = |doc: &DocInfo, steps: &str| {
        let script = format!(
            "var more = getTemplate('More'), cover = getTemplate('Cover'); {steps} console.println(more.hidden + ' ' + cover.hidden + ' ' + numPages);"
        );
        let o = run(&script, &Event::field("Mouse Up", "agree", ""), doc, &fields(), &[], Limits::default());
        assert_eq!(o.error, None);
        o.console.concat()
    };
    assert_eq!(hidden(&paged(), ""), "true false 2");
    // Carried out: shown and hidden again, and read by another Template object of that name.
    assert_eq!(hidden(&paged(), "more.hidden = false;"), "false false 3");
    assert_eq!(hidden(&paged(), "more.hidden = false; more.hidden = true;"), "true false 2");
    assert_eq!(hidden(&paged(), "cover.hidden = true;"), "true true 1");
    assert_eq!(hidden(&paged(), "getTemplate('More').hidden = false; this.templates[1].hidden = true;"), "false true 2");
    // Setting what it is changes nothing, and stays.
    assert_eq!(hidden(&paged(), "more.hidden = true; cover.hidden = false;"), "true false 2");
    // A run that may not change the pages: the request is made and refused by the document.
    let refused = DocInfo { template_edits: 0, ..paged() };
    assert_eq!(hidden(&refused, "more.hidden = false; cover.hidden = true;"), "true false 2");
    // Past the run's limit of three: the fourth is not carried out.
    assert_eq!(hidden(&paged(), "more.hidden = false; more.hidden = true; more.hidden = false; cover.hidden = true;"), "false false 3");
    // The last page can't be hidden.
    let mut one = DocInfo { num_pages: 1, page_boxes: vec![[[0.0, 0.0, 210.0, 310.0]; 5]], page_rotations: vec![0], ..paged() };
    one.template_pages[1].as_mut().unwrap().at = Some(0);
    assert_eq!(hidden(&one, "cover.hidden = true;"), "true false 1");
    // A template whose page the document does not know is neither shown nor hidden.
    let unknown = DocInfo { template_pages: vec![], ..paged() };
    assert_eq!(hidden(&unknown, "more.hidden = false; cover.hidden = true;"), "true false 2");
    // A request dropped for the run's request limit was never made.
    let many = format!("for (var i = 0; i < {}; i++) this.pageNum = 0; more.hidden = false;", crate::MAX_EFFECTS);
    assert!(hidden(&paged(), &many).starts_with("true false 2"));
}

/// Page numbers that aren't one land on the first page or past the last, where the document
/// clamps them.
#[test]
fn spawn_pages_that_are_not_numbers_are_clamped() {
    for (arg, page) in [("NaN", 0), ("-5", 0), ("Infinity", usize::MAX), ("-Infinity", 0), ("1e300", usize::MAX), ("'2'", 2)] {
        let o = run_templated(&format!("getTemplate('More').spawn({arg}, true, false);"));
        assert_eq!(o.requests, [Request::SpawnTemplate { name: "More".into(), page, rename: true, overlay: false }], "{arg}");
    }
}

/// A template name longer than a console line is asked for whole, never clipped: a cut name
/// could name another template.
#[test]
fn long_template_names_are_asked_for_whole() {
    let long = "T".repeat(5000);
    let doc = DocInfo { templates: vec![(long.clone(), true)], ..doc() };
    let script = "var t = this.templates[0]; t.spawn(0, false, false); t.hidden = false;";
    let o = run(script, &Event::field("Mouse Up", "agree", ""), &doc, &fields(), &[], Limits::default());
    assert_eq!(o.error, None);
    assert_eq!(
        o.requests,
        [
            Request::SpawnTemplate { name: long.clone(), page: 0, rename: false, overlay: false },
            Request::SetTemplateHidden { name: long, hidden: false },
        ]
    );
}

/// Arrays assigned to several fields are held to one run-wide budget, and replacing a field's
/// array frees its charge.
#[test]
fn retained_array_text_is_charged_across_fields() {
    let fill = "var s = 'x'; while (s.length < 65536) s += s; var a = []; for (var i = 0; i < 320; i++) a.push(s);";
    let one = |tail: &str| go(&format!("{fill} {tail}"), &Event::field("Calculate", "total", ""));
    let o = one("getField('qty').textColor = a; getField('qty').textColor = a; getField('zip').textColor = ['RGB'];");
    assert_eq!(o.error, None, "replacing an array frees its charge: {:?}", o.error);
    let o = one("getField('qty').textColor = a; getField('zip').fillColor = a;");
    assert!(o.error.as_deref().is_some_and(|e| e.contains("hold more than")), "{:?}", o.error);
}

#[test]
fn string_arrays_refuse_aggregate_text_before_request_clipping() {
    let o = go("resetForm(new Array(65).fill('x'.repeat(1 << 19)));", &Event::doc("Console"));
    assert!(o.error.as_deref().is_some_and(|e| e.contains("string array byte limit")), "{:?}", o.error);
    assert!(o.requests.is_empty() && o.changed.is_empty());
}

#[test]
fn reset_call_limit_precedes_argument_conversion_and_survives_catches() {
    let o = go("for(var i=0;i<64;i++)resetForm();resetForm([{toString(){throw Error('argument read');}}]);", &Event::doc("Console"));
    assert!(o.error.as_deref().is_some_and(|e| e.contains("reset call limit")), "{:?}", o.error);
    assert_eq!(o.requests.iter().filter(|r| matches!(r, Request::Reset(_))).count(), 64);
}

#[test]
fn caught_reset_limit_cannot_admit_additional_resets() {
    let out = go("for(var i=0;i<10000;i++){try{resetForm();}catch(e){}} getField('price').value=99;", &Event::doc("Console"));
    assert_eq!(out.error, None);
    assert!(out.reset_limit_exceeded);
    assert_eq!(out.requests.iter().filter(|r| matches!(r, Request::Reset(_))).count(), 64);
}

#[test]
fn af_simple_calculate_expands_groups_and_duplicate_names() {
    let fields = vec![
        FieldState::new("row.0", FieldType::Text, vec!["2".into()]),
        FieldState::new("row.1", FieldType::Text, vec!["3".into()]),
        FieldState::new("row.1", FieldType::Text, vec!["5".into()]),
        FieldState::new("rowExtra", FieldType::Text, vec!["100".into()]),
        // A multiple-selection list counts its first value, as the native Simple calculation does.
        FieldState::new("picks", FieldType::ListBox, vec!["4".into(), "6".into()]),
    ];
    for (op, names, expected) in [
        ("SUM", "['row']", 10.0),
        ("SUM", "['row.1']", 8.0),
        ("SUM", "['row','row.1']", 18.0),
        ("PRD", "['row']", 30.0),
        ("AVG", "['row']", 10.0 / 3.0),
        ("MIN", "['row']", 2.0),
        ("MAX", "['row']", 5.0),
        ("SUM", "['picks']", 4.0),
        ("MAX", "['picks']", 4.0),
        ("SUM", "['missing']", 0.0),
        ("PRD", "['missing']", 0.0),
        ("AVG", "['missing']", 0.0),
        ("MIN", "[]", 0.0),
        ("MAX", "[]", 0.0),
    ] {
        let script = format!("event.value=AFSimple_Calculate('{op}',{names});event.value;");
        let out = run(&script, &Event::field("Calculate", "out", ""), &Default::default(), &fields, &[], Default::default());
        assert_eq!(out.error, None, "{script}");
        assert!((out.result.unwrap().parse::<f64>().unwrap() - expected).abs() < 1e-10, "{script}");
    }
}
#[test]
fn af_simple_calculate_bounds_selector_work_before_expansion() {
    let fields = vec![FieldState::new("n", FieldType::Text, vec!["1".into()]); 4096];
    let out =
        run("AFSimple_Calculate('SUM',new Array(4096).fill('n'));", &Event::doc("Console"), &Default::default(), &fields, &[], Default::default());
    assert!(out.error.as_deref().is_some_and(|e| e.contains("calculation field lookup exceeds")));
}

/// A link action's `event.target` is the document (#2081, ported), and the event can still be
/// serialized: the target isn't enumerable, so `JSON.stringify` doesn't walk back into it.
#[test]
fn a_link_events_target_is_the_document() {
    let link = Event { kind: "Link".into(), ..Event::doc("Mouse Up") };
    let o = go("JSON.stringify(event); JSON.stringify(this); (event.target === this) + ':' + event.type + ':' + event.name", &link);
    assert_eq!(o.error, None);
    assert_eq!(o.result.as_deref(), Some("true:Link:Mouse Up"));
    assert_eq!(go("event.target === null", &Event::doc("Console")).result.as_deref(), Some("true"), "other document events keep none");
}

/// `app.openDoc` only queues a request (the viewer asks before opening a file) and answers null;
/// another document as the base, another file system or extra options are refused (#2081).
#[test]
fn open_doc_queues_a_request_for_the_current_documents_folder_only() {
    let link = Event { kind: "Link".into(), ..Event::doc("Mouse Up") };
    for call in [
        "app.openDoc({cPath:'other.pdf',oDoc:this})",
        "app.openDoc('other.pdf',this)",
        "app.openDoc('other.pdf',event.target)",
        "app.openDoc({cPath:'other.pdf',oDoc:this,cFS:''})",
        "app.openDoc('other.pdf',null)",
        "app.openDoc({cPath:'other.pdf'},null,undefined)",
    ] {
        let o = go(&format!("getField('price').value='17'; {call} === null"), &link);
        assert_eq!(o.error, None, "{call}");
        assert_eq!(o.result.as_deref(), Some("true"), "{call}");
        assert_eq!(o.requests, [Request::OpenDoc("other.pdf".into())], "{call}");
    }
    for call in [
        "app.openDoc({cPath:'other.pdf',oDoc:{}})",
        "app.openDoc('other.pdf',{})",
        "app.openDoc('other.pdf',Object.create(this))",
        "app.openDoc('other.pdf',new Proxy(this,{}))",
        "app.openDoc('other.pdf',getField('price'))",
        "app.openDoc('other.pdf',this,true)",
        "app.openDoc({cPath:'other.pdf',oDoc:this,cFS:'CHTTP'})",
        "app.openDoc({cPath:'other.pdf'},this)",
        "app.openDoc('')",
    ] {
        let o = go(call, &link);
        assert!(o.error.as_deref().is_some_and(|e| e.contains("openDoc")), "{call}: {:?}", o.error);
        assert!(o.requests.is_empty(), "{call}");
    }
}

/// A popup menu with no items answers null without asking, so the next menu still gets its own
/// answer, and empty menus count toward the prompt limit (#2081).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn an_empty_popup_menu_answers_null_without_asking() {
    let job = |script: &str| crate::session::Job {
        script: script.into(),
        event: Event { kind: "Link".into(), ..Event::doc("Mouse Up") },
        doc: doc(),
        fields: Arc::new(Vec::new()),
        doc_scripts: Vec::new(),
        calculations: Vec::new(),
    };
    let mut s = crate::session::ScriptSession::default();
    let o = s.run(
        job("var a = app.popUpMenuEx(); var b = app.popUpMenuEx({cName:'B', cReturn:'b'}); app.popUpMenuEx.apply(app, []); String(a) + ':' + b"),
        &[Some("b".into())],
    );
    assert_eq!(o.error, None);
    assert_eq!(o.result.as_deref(), Some("null:b"));
    let o = s.run(job("for (var i = 0; i < 33; i++) app.popUpMenuEx();"), &[]);
    assert!(o.error.as_deref().is_some_and(|e| e.contains("too many interactive prompts")), "{:?}", o.error);
}

/// `getOCGs` lists the document's layers; setting `state` turns one, which the run reports, and
/// a document without layers gives `null` (#169, from #4751).
#[test]
fn get_ocgs_lists_layers_and_reports_the_ones_a_script_turns() {
    let layers =
        vec![crate::Layer { name: "Frame 1".into(), on: true, initial: true }, crate::Layer { name: "Frame 2".into(), on: false, initial: false }];
    let layered = DocInfo { layers, ..doc() };
    let out = run(
        "var o = this.getOCGs(); var before = o.map(function (l) { return l.name + '=' + l.state + '/' + l.initState; }).join(','); \
         o[0].state = false; o[1].state = true; before + ' ' + o[1].state;",
        &Event::doc("Console"),
        &layered,
        &[],
        &[],
        Default::default(),
    );
    assert_eq!(out.error, None);
    assert_eq!(out.result.as_deref(), Some("Frame 1=true/true,Frame 2=false/false true"));
    assert_eq!(out.layers, [(0, false), (1, true)]);
    let none = run("this.getOCGs() === null;", &Event::doc("Console"), &doc(), &[], &[], Default::default());
    assert_eq!(none.result.as_deref(), Some("true"));
}

/// `toSource` writes plain state as a JavaScript literal of the same value (#269, from #344).
/// Scripts here can't `eval` it back (strings never compile), so the exact text is checked.
#[test]
fn to_source_writes_plain_state_as_a_literal() {
    let event = Event::doc("Console");
    let out = go(
        "var v = {tab: 2, name: 'a \"q\"\\n', on: true, none: null, list: ['qty', null, undefined, 1.5, [3]]}; \
         [v.toSource(), [1, 'x'].toSource(), ({}).toSource()].join('|');",
        &event,
    );
    assert_eq!(out.error, None, "{out:?}");
    assert_eq!(
        out.result.as_deref(),
        Some(r#"({"tab":2, "name":"a \"q\"\n", "on":true, "none":null, "list":["qty", null, undefined, 1.5, [3]]})|[1, "x"]|({})"#)
    );
    assert!(go("Object.keys({}).indexOf('toSource') < 0 && !({}).propertyIsEnumerable('toSource');", &event).result.as_deref() == Some("true"));
}

/// `toSource` refuses what it can't write faithfully or within its bounds, with an error the
/// script can catch.
#[test]
fn to_source_refuses_cycles_functions_and_oversized_state() {
    let event = Event::doc("Console");
    for (script, expected) in [
        ("var v = {}; v.v = v; v.toSource();", "refers to itself"),
        ("({f: function () {}}).toSource();", "functions"),
        ("var v = []; v.length = 1000000; v.toSource();", "too long"),
        ("var v = []; for (var i = 0; i < 100; i++) v = [v]; v.toSource();", "nested too deeply"),
        ("var s = new Array(4097).join('x'); var v = []; for (var i = 0; i < 300; i++) v.push(s); v.toSource();", "too long"),
        ("({when: new Date(0)}).toSource();", "only plain objects"),
        ("[/x/].toSource();", "only plain objects"),
        ("function C() { this.a = 1; } new C().toSource();", "only plain objects"),
        ("var v = JSON.parse('{\"__proto__\": 1}'); v.toSource();", "__proto__"),
    ] {
        let out = go(script, &event);
        assert!(out.error.as_deref().is_some_and(|e| e.contains(expected)), "{script}: {out:?}");
    }
    let out = go("try { var v = {}; v.v = v; v.toSource(); 'no'; } catch (e) { 'caught'; }", &event);
    assert_eq!(out.result.as_deref(), Some("caught"));
}

/// `setItems` replaces a choice field's items (text, or [text, export] pairs), keeping the value
/// when an item still has it; `setAction` records the script for its trigger, the last one
/// winning. Both refuse what they can't do.
#[test]
fn set_items_and_set_action_change_the_field() {
    let event = Event::doc("Console");
    let out = go(
        "var f = getField('size'); f.setItems([['Medium', 'm'], 'Huge', ['Tiny']]); \
         f.setAction('OnFocus', 'console.println(1)'); f.setAction('OnFocus', 'console.println(2)'); f.setAction('Keystroke', 'event.rc = true;'); \
         [f.numItems, f.getItemAt(1, true), f.getItemAt(2, false), f.value].join('|');",
        &event,
    );
    assert_eq!(out.error, None, "{out:?}");
    assert_eq!(out.result.as_deref(), Some("3|Huge|Tiny|m"));
    let size = out.changed.iter().find(|f| f.name == "size").unwrap();
    assert_eq!(size.options, [("m".into(), "Medium".into()), ("Huge".into(), "Huge".into()), ("Tiny".into(), "Tiny".into())]);
    assert_eq!(size.actions, [("OnFocus".into(), "console.println(2)".into()), ("Keystroke".into(), "event.rc = true;".into())]);

    let out = go("var f = getField('size'); f.setItems(['a', 'b']); f.value;", &event);
    assert_eq!(out.result.as_deref(), Some("a"), "the old value is gone: the first item's");

    for (script, expected) in [
        ("getField('price').setItems(['a']);", "not a combo box or list box"),
        ("getField('size').setItems('a');", "needs an array"),
        ("var a = []; a.length = 20000; getField('size').setItems(a);", "at most"),
        ("getField('size').setAction('Explode', 'x');", "unknown trigger"),
    ] {
        let out = go(script, &event);
        assert!(out.error.as_deref().is_some_and(|e| e.contains(expected)), "{script}: {out:?}");
    }
}
