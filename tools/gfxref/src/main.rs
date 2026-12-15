//! `gfxref <out.ppm> [clay|ember]`: draw gfx's sample scene with the fonts
//! in third_party/fonts, as the `fonts` program does on kiln, and write it
//! as a binary PPM (what the display server shows of it: over black).

use gfx::{Canvas, Font, Rect, Theme, sample};

fn font(path: &str) -> Font {
    let data = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {}", path, e));
    Font::from_bytes(&data).unwrap_or_else(|e| panic!("{}: {}", path, e))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some(out) = args.get(1) else {
        eprintln!("usage: gfxref <out.ppm> [clay|ember]");
        std::process::exit(2);
    };
    let theme = args.get(2).map_or(Some(gfx::theme::CLAY), |n| Theme::by_name(n)).expect("no such theme");
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../third_party/fonts/");
    let (mut ui, mut mono) = (font(&format!("{root}Inter-Regular.ttf")), font(&format!("{root}JetBrainsMono-Regular.ttf")));
    let mut cv = Canvas::new(sample::W, sample::H).unwrap();
    sample::draw(&mut cv, &mut ui, &mut mono, &theme);
    let (w, h) = (sample::W as usize, sample::H as usize);
    let mut px = vec![0u32; w * h];
    cv.copy_to(Rect::new(0, 0, w as i32, h as i32), &mut px, w);
    let mut ppm = format!("P6\n{} {}\n255\n", w, h).into_bytes();
    for p in px {
        ppm.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
    }
    std::fs::write(out, ppm).unwrap_or_else(|e| panic!("{}: {}", out, e));
}
