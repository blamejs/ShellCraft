use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use craft::atomic::WriteOptions;
use craft::egui;
use craft::i18n::{Word, WordTemplate, Words};
use craft::ui::{InstallSpec, install};
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

mod preview;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let words = Words::english();
    let text = |key| words.get(Word::plain(key)).into_owned();
    let mut screen = preview::Screen::Terminal;
    let mut screenshot = None;
    if let Some(flag) = args.next() {
        let usage = || text("Use shellcraft or shellcraft --screenshot <screen> <file.png>.");
        if flag == "--help" || flag == "-h" {
            if args.next().is_some() {
                return Err(usage().into());
            }
            let mut output = io::stdout().lock();
            writeln!(output, "{}", usage())?;
            writeln!(output, "{}", text("Choose terminal, accounts, hosts, agent, palette, settings, or tools."))?;
            return Ok(());
        }
        if flag != "--screenshot" {
            return Err(usage().into());
        }
        let name = args.next().and_then(|v| v.into_string().ok()).ok_or_else(|| text("A screen name is required."))?;
        screen = preview::Screen::parse(&name).ok_or_else(|| text("Choose terminal, accounts, hosts, agent, palette, settings, or tools."))?;
        let path = PathBuf::from(args.next().ok_or_else(|| text("A screenshot path is required."))?);
        if args.next().is_some() {
            return Err(text("Use one screen name and one screenshot path.").into());
        }
        if !path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("png")) {
            return Err(text("The screenshot file must have a .png extension.").into());
        }
        screenshot = Some(path);
    }

    let (capture, capture_output) = screenshot
        .map(|path| {
            let (send, receive) = mpsc::sync_channel(1);
            (send, (path, receive))
        })
        .unzip();
    let capturing = capture.is_some();
    let icon = image::load_from_memory(include_bytes!("../../../assets/app-icon/hicolor/64x64/apps/sh.shellcraft.ShellCraft.png"))?.into_rgba8();
    let icon = Arc::new(egui::IconData { width: icon.width(), height: icon.height(), rgba: icon.into_raw() });
    let theme = Arc::new(craft::theme::format::parse(include_bytes!("shellcraft-theme.json"))?.theme);
    let sizes = Arc::new(craft::theme::AppSizes::parse(include_bytes!("shellcraft-sizes.json"))?);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1440.0, 900.0]).with_min_inner_size([900.0, 600.0]).with_icon(Arc::clone(&icon)),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "ShellCraft",
        options,
        Box::new(move |cc| {
            let spec = InstallSpec::new(craft::host::target::ShellInfo::current(), Arc::new(craft::window::system::SystemWindows));
            install(&cc.egui_ctx, spec).map_err(|error| {
                let message = words.get(Word::plain("Could not initialize the interface: {error}"));
                WordTemplate::new(message).fill(&[("error", &format!("{error:?}"))])
            })?;
            if capturing {
                cc.egui_ctx.all_styles_mut(|style| style.animation_time = 0.0);
            }
            let pixels = egui::ColorImage::from_rgba_unmultiplied([icon.width as usize, icon.height as usize], &icon.rgba);
            let logo = cc.egui_ctx.load_texture("shellcraft-icon", pixels, egui::TextureOptions::LINEAR);
            Ok(Box::new(preview::Preview::new(screen, capture, logo, theme, sizes)))
        }),
    )?;
    if let Some((path, receive)) = capture_output {
        let captured = receive.try_recv()?;
        let [width, height] = captured.size;
        WriteOptions::default().atomic_write_with(&path, |file| {
            PngEncoder::new(file).write_image(captured.as_raw(), width as u32, height as u32, ExtendedColorType::Rgba8).map_err(std::io::Error::other)
        })?;
    }
    Ok(())
}
