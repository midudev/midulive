use super::*;

#[core::prelude::v1::test]
fn countdown_box_follows_font_size_and_background() {
    let mut countdown = Countdown::default();
    let (w, h) = countdown_size(&countdown).expect("medida");
    assert!(w > h && h > countdown.style.size, "caja {w}×{h}");
    countdown.style.size *= 2.0;
    let (w2, _) = countdown_size(&countdown).unwrap();
    assert!(w2 > w * 1.5, "al duplicar la letra la caja crece ({w} → {w2})");
    countdown.style.background = false;
    let (w3, h3) = countdown_size(&countdown).unwrap();
    assert!(w3 < w2 && h3 < h * 2.0);
    for font in CountdownFont::ALL {
        countdown.style.font = font;
        assert!(countdown_size(&countdown).is_some(), "{font:?}");
    }
}

#[core::prelude::v1::test]
fn countdown_fonts_are_distinct() {
    let names: Vec<String> = CountdownFont::ALL
        .iter()
        .map(|font| {
            let style = CountdownStyle { font: *font, ..CountdownStyle::default() };
            countdown_font(&style).fontName().to_string()
        })
        .collect();
    for (i, a) in names.iter().enumerate() {
        assert!(names[i + 1..].iter().all(|b| b != a), "tipografías repetidas: {names:?}");
    }
}

#[core::prelude::v1::test]
fn countdown_digits_have_fixed_width() {
    for font in CountdownFont::ALL {
        let mut countdown = Countdown::default();
        countdown.style.font = font;
        countdown.duration_secs = 11 * 60 + 11;
        let ones = countdown_size(&countdown).unwrap();
        countdown.duration_secs = 8 * 60 + 8;
        let eights = countdown_size(&countdown).unwrap();
        assert!((ones.0 - eights.0).abs() <= 1.0, "{font:?}: {ones:?} vs {eights:?}");
    }
}
