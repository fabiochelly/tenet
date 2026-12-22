//! « À propos de Tenet » : logo, version et construction, ce qui est intégré, licences,
//! et de quoi copier ces informations pour un rapport de bogue.

use egui::{Align2, Color32, CornerRadius, FontId, Id, Rect, Sense, Stroke, TextureHandle, pos2, vec2};

use crate::i18n::t;
use crate::{theme, widgets};

const REPO: &str = "https://github.com/fabiochelly/tenet";

/// Les briques intégrées : (nom, rôle, licence).
const PARTS: &[(&str, &str, &str)] = &[
    ("egui · eframe", "Interface, rendu OpenGL", "MIT / Apache-2.0"),
    ("Tree-sitter", "Analyse syntaxique incrémentale", "MIT"),
    ("Mago 1.65", "Analyse PHP résidente (tenet-mago)", "MIT / Apache-2.0"),
    ("ripgrep (grep, ignore)", "Recherche dans le projet", "MIT / Unlicense"),
    ("Ropey", "Texte des documents", "MIT"),
    ("Alacritty", "Terminal intégré", "Apache-2.0"),
    ("russh · russh-sftp", "SSH des bases et des déploiements", "Apache-2.0"),
        ("IntelliJ (icônes)", "Icônes de fichiers et de symboles", "Apache-2.0"),
    ("vscode-icons", "Icône PHP", "MIT"),
    ("Devicon · Simple Icons", "Logos MySQL et MariaDB", "MIT / CC0-1.0"),
];

#[derive(Default)]
pub struct About {
    pub open: bool,
    logo: Option<TextureHandle>,
    copied: bool,
}

/// Version, commit, date, compilateur, système : une ligne par information.
pub fn build_info() -> Vec<(&'static str, String)> {
    let commit = env!("TENET_COMMIT");
    let mut v = vec![("Version", env!("CARGO_PKG_VERSION").to_string())];
    if !commit.is_empty() {
        v.push(("Commit", format!("{commit} ({})", env!("TENET_COMMIT_DATE"))));
    }
    v.push(("Compilateur", format!("{} · {}", env!("TENET_RUSTC"), env!("TENET_PROFILE"))));
    v.push(("Système", format!("{} {}", std::env::consts::OS, std::env::consts::ARCH)));
    if let Ok(d) = std::env::var("XDG_CURRENT_DESKTOP") {
        let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
        v.push(("Bureau", format!("{d} ({session})")));
    }
    v
}

impl About {
    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        let screen = ctx.content_rect();
        let logo = self
            .logo
            .get_or_insert_with(|| {
                let px = (112.0 * ctx.pixels_per_point()).round() as u32;
                let img = egui_extras::image::load_svg_bytes_with_size(include_bytes!("../assets/tenet.svg"), egui::SizeHint::Size { width: px, height: px, maintain_aspect_ratio: true }, &Default::default()).unwrap_or_else(|_| egui::ColorImage::new([1, 1], vec![Color32::TRANSPARENT]));
                ctx.load_texture("tenet-logo", img, egui::TextureOptions::LINEAR)
            })
            .clone();
        let info = build_info();
        let size = vec2(620.0, 640.0f32.min(screen.height() - 40.0));
        let rect = Rect::from_center_size(screen.center(), size);
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let resp = egui::Area::new(Id::unique("about-window")).order(egui::Order::Foreground).fixed_pos(rect.min).show(ctx, |ui| {
            widgets::capture_input(ui);
            // Voile derrière la fenêtre, dans son calque : toujours dessous, jamais par-dessus.
            ui.ctx().layer_painter(ui.layer_id()).rect_filled(screen, 0.0, Color32::from_black_alpha(120));
            egui::Frame::new()
                .fill(theme::SOLID)
                .stroke(Stroke::new(1.0, theme::BORDER_STRONG))
                .corner_radius(CornerRadius::same(14))
                .shadow(egui::Shadow { offset: [0, 18], blur: 48, spread: 0, color: Color32::from_black_alpha(200) })
                .show(ui, |ui| {
                    ui.set_min_size(size);
                    ui.set_max_size(size);
                    let r = ui.max_rect();
                    let p = ui.painter().clone();
                    // Bandeau : un halo indigo derrière le logo.
                    let band = Rect::from_min_size(r.min, vec2(r.width(), 200.0));
                    for (i, a) in [(0, 0.10f32), (1, 0.06), (2, 0.03)] {
                        p.circle_filled(pos2(band.center().x, band.top() + 92.0), 90.0 + i as f32 * 40.0, widgets::alpha(theme::ACCENT, a));
                    }
                    p.image(logo.id(), Rect::from_center_size(pos2(band.center().x, band.top() + 78.0), vec2(112.0, 112.0)), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                    p.text(pos2(band.center().x, band.top() + 152.0), Align2::CENTER_CENTER, "Tenet", widgets::semibold(28.0), theme::TEXT);
                    p.text(pos2(band.center().x, band.top() + 182.0), Align2::CENTER_CENTER, t("L'éditeur de code rapide, écrit en Rust"), FontId::proportional(13.5), theme::MUTED);
                    // Croix.
                    let close_r = Rect::from_center_size(pos2(r.right() - 24.0, r.top() + 24.0), vec2(26.0, 26.0));
                    let cr = ui.interact(close_r, Id::unique("about-close"), Sense::click());
                    if cr.hovered() {
                        p.rect_filled(close_r, 6.0, theme::RAISE);
                    }
                    widgets::close_cross(&p, close_r.center(), 5.0, if cr.hovered() { theme::TEXT } else { theme::MUTED });
                    if cr.clicked() {
                        close = true;
                    }
                    // Construction : deux colonnes, libellé discret, valeur en chasse fixe.
                    let mut y = band.bottom() + 18.0;
                    let x0 = r.left() + 48.0;
                    let x1 = r.left() + 170.0;
                    for (k, v) in &info {
                        p.text(pos2(x0, y), Align2::LEFT_CENTER, t(k), FontId::proportional(12.5), theme::FAINT);
                        p.text(pos2(x1, y), Align2::LEFT_CENTER, v, FontId::monospace(12.5), theme::TEXT);
                        y += 22.0;
                    }
                    y += 10.0;
                    p.hline((r.left() + 40.0)..=(r.right() - 40.0), y, Stroke::new(1.0, theme::BORDER));
                    y += 18.0;
                    p.text(pos2(x0, y), Align2::LEFT_CENTER, t("INTÉGRÉ").to_string(), FontId::proportional(11.0), theme::ACCENT_TEXT);
                    y += 22.0;
                    for (name, role, lic) in PARTS {
                        if y > r.bottom() - 76.0 {
                            break;
                        }
                        p.text(pos2(x0, y), Align2::LEFT_CENTER, *name, widgets::medium(12.5), theme::TEXT);
                        p.text(pos2(x0 + 180.0, y), Align2::LEFT_CENTER, t(role), FontId::proportional(12.0), theme::MUTED);
                        p.text(pos2(r.right() - 48.0, y), Align2::RIGHT_CENTER, *lic, FontId::proportional(11.5), theme::FAINT);
                        y += 20.0;
                    }
                    // Pied : copyright, puis boutons.
                    let foot = r.bottom() - 34.0;
                    p.text(pos2(x0, foot), Align2::LEFT_CENTER, "© 2026 Fabio Chelly · MIT", FontId::proportional(12.0), theme::FAINT);
                    let b2 = Rect::from_min_size(pos2(r.right() - 48.0 - 110.0, foot - 15.0), vec2(110.0, 30.0));
                    let b1 = Rect::from_min_size(pos2(b2.left() - 10.0 - 190.0, foot - 15.0), vec2(190.0, 30.0));
                    let label = if self.copied { t("Copié ✓") } else { t("Copier les informations") };
                    if button(ui, b1, "about-copy", label).clicked() {
                        let text = info.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join("\n");
                        ui.ctx().copy_text(format!("Tenet\n{text}"));
                        self.copied = true;
                    }
                    if button(ui, b2, "about-github", "GitHub").clicked() {
                        let _ = crate::platform::open_url(REPO);
                    }
                });
        });
        let outside = ctx.input(|i| i.pointer.any_pressed()) && !resp.response.rect.contains(ctx.input(|i| i.pointer.interact_pos().unwrap_or_default()));
        if close || outside {
            self.open = false;
            self.copied = false;
        }
    }
}

fn button(ui: &mut egui::Ui, r: Rect, id: &str, text: &str) -> egui::Response {
    let resp = ui.interact(r, Id::unique(id), Sense::click());
    let h = widgets::ease(ui.ctx(), resp.id, resp.hovered());
    ui.painter().rect_filled(r, 7.0, theme::mix(theme::RAISE, theme::RAISE_2, h));
    ui.painter().rect_stroke(r, 7.0, Stroke::new(1.0, theme::BORDER_STRONG), egui::StrokeKind::Inside);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, text, widgets::medium(13.0), theme::TEXT);
    resp
}

#[cfg(test)]
mod tests {
    #[test]
    fn build_info_has_version() {
        let info = super::build_info();
        assert_eq!(info[0].0, "Version");
        assert!(!info[0].1.is_empty());
    }
}
