//! 离屏截图工具：不创建窗口、不抓屏、不发网络请求。
//!
//! 用 egui 的 Context::run_ui 生成界面，经 Tessellator 得到三角形，
//! 再用纯软件光栅化写入 PNG。仅用于生成 README 截图，主程序运行时不会调用。
//!
//! 运行：
//!   CARGO_TARGET_DIR=/tmp/wrd-rust-target cargo run --bin screenshot

use std::collections::HashMap;
use std::path::PathBuf;

use eframe::egui;
use egui::epaint::{ClippedPrimitive, ImageData, Mesh, Primitive, TextureId};
use egui::{Pos2, Rect, TexturesDelta, Vec2};
use image::RgbaImage;
use weread_desktop_lib::app::{self, Page};

#[derive(Clone, Copy)]
struct Size {
    width: u32,
    height: u32,
    scale: f32,
}

fn main() {
    if let Err(err) = run() {
        eprintln!("截图失败：{err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    // 设置页显示 core::output_dir()/log_dir()，用中性目录避免把本机用户名与真实路径带进公开截图。
    std::env::set_var("WEREAD_PRIVATE", r"C:\Users\Public\WeReadDemo");
    let mut out_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .ok_or("找不到仓库根目录")?
        .join("docs")
        .join("screenshots");
    let mut size = Size {
        width: 1120,
        height: 680,
        scale: 1.0,
    };
    let mut all = false;
    let mut custom = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out-dir" => {
                out_dir = args.next().ok_or("缺少输出目录")?.into();
                custom = true;
            }
            "--width" => size.width = args.next().ok_or("缺少宽度")?.parse()?,
            "--height" => size.height = args.next().ok_or("缺少高度")?.parse()?,
            "--scale" => size.scale = args.next().ok_or("缺少缩放倍数")?.parse()?,
            "--all" => all = true,
            _ => return Err(format!("未知参数：{arg}").into()),
        }
    }
    if all && !custom {
        return Err("--all 需要指定 --out-dir".into());
    }
    if !(980..=2560).contains(&size.width)
        || !(580..=1600).contains(&size.height)
        || !(1.0..=2.0).contains(&size.scale)
    {
        return Err("支持逻辑尺寸 980×580 到 2560×1600，缩放 1 到 2 倍".into());
    }
    std::fs::create_dir_all(&out_dir)?;

    let mut specs = vec![
        (Page::Workshop, "01-workflow.png"),
        (Page::Shelf, "02-shelf.png"),
        (Page::Settings, "03-settings.png"),
    ];

    if all {
        specs.extend([
            (Page::Downloads, "04-history.png"),
            (Page::RunLog, "05-log.png"),
            (Page::Storage, "06-storage.png"),
            (Page::Workshop, "signed-out.png"),
            (Page::Workshop, "queue.png"),
            (Page::Workshop, "search-error.png"),
            (Page::Workshop, "long.png"),
        ]);
    }
    for (page, name) in specs {
        let image = render(page, size, name.trim_end_matches(".png"))?;
        let path = out_dir.join(name);
        image.save(&path)?;
        println!(
            "saved {} ({}x{})",
            path.display(),
            image.width(),
            image.height()
        );
    }
    Ok(())
}

fn render(page: Page, size: Size, scenario: &str) -> Result<RgbaImage, Box<dyn std::error::Error>> {
    let ctx = egui::Context::default();
    let mut app = app::App::demo_app(&ctx, page);

    app.demo_scenario(scenario);
    // 给对话框、滚动区域和文字布局留出稳定的帧。
    // 每帧都重新应用纹理增量，确保字体图集在 tessellate 前已就绪。
    let mut textures: HashMap<TextureId, ColorImage> = HashMap::new();
    let mut last_shapes = Vec::new();
    let mut last_ppp = 1.0f32;
    for frame in 0..4 {
        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                Vec2::new(size.width as f32, size.height as f32),
            )),
            time: Some(f64::from(frame) * 0.25),
            max_texture_side: Some(4096),
            ..Default::default()
        };
        raw.viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(size.scale);
        let mut output = ctx.run_ui(raw, |ui| app.paint(ui));
        apply_textures(&mut textures, &output.textures_delta);
        // epaint 要求纹理增量被处理后显式清空，否则 drop 时 panic。
        output.textures_delta.clear();
        last_shapes = std::mem::take(&mut output.shapes);
        last_ppp = output.pixels_per_point;
    }

    let primitives = ctx.tessellate(last_shapes, last_ppp);
    if (last_ppp - size.scale).abs() > 0.001 {
        return Err("渲染比例不一致".into());
    }
    let mut canvas = Canvas::new(
        (size.width as f32 * last_ppp).round() as u32,
        (size.height as f32 * last_ppp).round() as u32,
    );
    let physical = |r: Rect| Rect::from_min_max(r.min * last_ppp, r.max * last_ppp);
    for mut prim in primitives {
        prim.clip_rect = physical(prim.clip_rect);
        match &mut prim.primitive {
            Primitive::Mesh(m) => {
                for v in &mut m.vertices {
                    v.pos *= last_ppp;
                }
            }
            Primitive::Clear(r) => *r = physical(*r),
            Primitive::Callback(_) => {}
        }
        draw_primitive(&mut canvas, &textures, prim);
    }
    Ok(canvas.into_image())
}

// ---------------------------------------------------------------- 纹理处理

#[derive(Clone)]
struct ColorImage {
    width: usize,
    height: usize,
    /// 预乘 alpha 的 RGBA 字节，行优先。
    pixels: Vec<[u8; 4]>,
}

impl ColorImage {
    fn from_epaint(img: &egui::ColorImage) -> Self {
        let width = img.width();
        let height = img.height();
        // Color32 存储的已是预乘 alpha 的 sRGBA，直接用原始字节。
        let pixels = img.pixels().iter().map(|c| c.to_array()).collect();
        Self {
            width,
            height,
            pixels,
        }
    }

    fn patch(&mut self, pos: [usize; 2], patch: &ColorImage) {
        for y in 0..patch.height {
            for x in 0..patch.width {
                let dx = pos[0] + x;
                let dy = pos[1] + y;
                if dx < self.width && dy < self.height {
                    self.pixels[dy * self.width + dx] = patch.pixels[y * patch.width + x];
                }
            }
        }
    }

    fn sample(&self, u: f32, v: f32) -> [u8; 4] {
        if self.width == 0 || self.height == 0 {
            return [255, 255, 255, 255];
        }
        let x = (u * self.width as f32) as isize;
        let y = (v * self.height as f32) as isize;
        let x = x.clamp(0, self.width as isize - 1) as usize;
        let y = y.clamp(0, self.height as isize - 1) as usize;
        self.pixels[y * self.width + x]
    }
}

fn apply_textures(textures: &mut HashMap<TextureId, ColorImage>, delta: &TexturesDelta) {
    for (id, deltas) in &delta.set {
        for d in deltas {
            let img = match &d.image {
                ImageData::Color(c) => ColorImage::from_epaint(c),
            };
            match d.pos {
                Some(pos) => {
                    let entry = textures.entry(*id).or_insert_with(|| ColorImage {
                        width: 0,
                        height: 0,
                        pixels: Vec::new(),
                    });
                    if entry.width == 0 {
                        entry.width = img.width;
                        entry.height = img.height;
                        entry.pixels = vec![[0, 0, 0, 0]; img.width * img.height];
                    }
                    entry.patch(pos, &img);
                }
                None => {
                    textures.insert(*id, img);
                }
            }
        }
    }
    for id in &delta.free {
        textures.remove(id);
    }
}

// ---------------------------------------------------------------- 光栅化

struct Canvas {
    width: u32,
    height: u32,
    /// 预乘 alpha RGBA，行优先。
    buf: Vec<[f32; 4]>,
}

impl Canvas {
    fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            buf: vec![[0.0; 4]; (width * height) as usize],
        }
    }

    fn blend(&mut self, x: u32, y: u32, src: [f32; 4]) {
        if x >= self.width || y >= self.height {
            return;
        }
        let dst = &mut self.buf[(y * self.width + x) as usize];
        let sa = src[3];
        if sa <= 0.0 {
            return;
        }
        // 标准 source-over，两端都是预乘 alpha。
        let out_a = sa + dst[3] * (1.0 - sa);
        if out_a <= 0.0 {
            *dst = [0.0; 4];
            return;
        }
        for c in 0..3 {
            dst[c] = src[c] + dst[c] * (1.0 - sa);
        }
        dst[3] = out_a;
    }

    fn into_image(self) -> RgbaImage {
        let mut img = RgbaImage::new(self.width, self.height);
        for (i, px) in self.buf.iter().enumerate() {
            let a = px[3].clamp(0.0, 1.0);
            // 反预乘，image 需要非预乘 RGBA。
            let unpremul = |c: f32| -> u8 {
                if a <= 0.0 {
                    0
                } else {
                    ((c / a).clamp(0.0, 1.0) * 255.0).round() as u8
                }
            };
            img.put_pixel(
                (i % self.width as usize) as u32,
                (i / self.width as usize) as u32,
                image::Rgba([
                    unpremul(px[0]),
                    unpremul(px[1]),
                    unpremul(px[2]),
                    (a * 255.0).round() as u8,
                ]),
            );
        }
        img
    }
}

fn draw_primitive(
    canvas: &mut Canvas,
    textures: &HashMap<TextureId, ColorImage>,
    prim: ClippedPrimitive,
) {
    let mesh = match prim.primitive {
        Primitive::Mesh(m) => m,
        Primitive::Clear(rect) => {
            let clip = intersect_clip(rect, prim.clip_rect, canvas);
            for y in clip.y_range() {
                for x in clip.x_range() {
                    canvas.buf[(y * canvas.width + x) as usize] = [0.0; 4];
                }
            }
            return;
        }
        Primitive::Callback(_) => return,
    };
    let tex = textures.get(&mesh.texture_id);
    let white = ColorImage {
        width: 1,
        height: 1,
        pixels: [[255, 255, 255, 255]].to_vec(),
    };
    let tex = tex.unwrap_or(&white);
    raster_mesh(canvas, &mesh, tex, prim.clip_rect);
}

struct Clip {
    min_x: u32,
    max_x: u32,
    min_y: u32,
    max_y: u32,
}

impl Clip {
    fn x_range(&self) -> std::ops::Range<u32> {
        self.min_x..self.max_x
    }
    fn y_range(&self) -> std::ops::Range<u32> {
        self.min_y..self.max_y
    }
}

fn intersect_clip(rect: Rect, clip: Rect, canvas: &Canvas) -> Clip {
    let screen_max = Pos2::new(canvas.width as f32, canvas.height as f32);
    let min = rect.min.max(clip.min).max(Pos2::ZERO);
    let max = rect.max.min(clip.max).min(screen_max);
    Clip {
        min_x: min.x.floor().max(0.0) as u32,
        max_x: max.x.ceil().min(canvas.width as f32) as u32,
        min_y: min.y.floor().max(0.0) as u32,
        max_y: max.y.ceil().min(canvas.height as f32) as u32,
    }
}

fn raster_mesh(canvas: &mut Canvas, mesh: &Mesh, tex: &ColorImage, clip_rect: Rect) {
    if mesh.vertices.is_empty() {
        return;
    }
    // 按三角形计算像素边界，避免每个字形遍历整块文本的像素。
    for tri in mesh.indices.as_chunks::<3>().0 {
        let a = &mesh.vertices[tri[0] as usize];
        let b = &mesh.vertices[tri[1] as usize];
        let c = &mesh.vertices[tri[2] as usize];
        let bbox = Rect::from_min_max(a.pos.min(b.pos).min(c.pos), a.pos.max(b.pos).max(c.pos));
        let clip = intersect_clip(bbox, clip_rect, canvas);
        let area = edge(a.pos, b.pos, c.pos);
        if area.abs() < 1e-9 {
            continue;
        }
        for y in clip.y_range() {
            for x in clip.x_range() {
                let p = Pos2::new(x as f32 + 0.5, y as f32 + 0.5);
                let w0 = edge(b.pos, c.pos, p) / area;
                let w1 = edge(c.pos, a.pos, p) / area;
                let w2 = edge(a.pos, b.pos, p) / area;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                let u = w0 * a.uv.x + w1 * b.uv.x + w2 * c.uv.x;
                let v = w0 * a.uv.y + w1 * b.uv.y + w2 * c.uv.y;
                let tx = tex.sample(u, v);
                let ta = tx[3] as f32 / 255.0;
                // epaint 顶点色与纹理都是预乘 alpha 的 sRGB；顶点色是 u8（0–255），
                // 必须先归一化到 0–1 再乘纹理（纹理 sample 已归一化），否则覆盖整个色域。
                let r =
                    (w0 * a.color.r() as f32 + w1 * b.color.r() as f32 + w2 * c.color.r() as f32)
                        / 255.0
                        * (tx[0] as f32 / 255.0);
                let g =
                    (w0 * a.color.g() as f32 + w1 * b.color.g() as f32 + w2 * c.color.g() as f32)
                        / 255.0
                        * (tx[1] as f32 / 255.0);
                let bl =
                    (w0 * a.color.b() as f32 + w1 * b.color.b() as f32 + w2 * c.color.b() as f32)
                        / 255.0
                        * (tx[2] as f32 / 255.0);
                let alpha =
                    (w0 * a.color.a() as f32 + w1 * b.color.a() as f32 + w2 * c.color.a() as f32)
                        / 255.0
                        * ta;
                canvas.blend(x, y, [r, g, bl, alpha]);
            }
        }
    }
}

fn edge(a: Pos2, b: Pos2, p: Pos2) -> f32 {
    (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x)
}
