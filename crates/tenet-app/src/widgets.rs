//! Le kit de composants, repris de csvfab : lignes de menu (icône, libellé, raccourci), têtes de
//! section, séparateurs, touches, bouton d'icône, cadre des menus, recherche floue. Les
//! transitions de survol ne demandent des images que pendant qu'elles bougent (90 ms).

use egui::{Align2, Color32, Context, FontFamily, FontId, Id, Rect, Response, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::icons::{self, Icon};
use crate::theme;

pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(crate::fonts::UI_MEDIUM.into()))
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(crate::fonts::UI_SEMIBOLD.into()))
}

/// Sur un pixel physique entier.
pub fn snap(ctx: &Context, x: f32) -> f32 {
    let ppp = ctx.pixels_per_point();
    (x * ppp).round() / ppp
}

pub fn alpha(c: Color32, a: f32) -> Color32 {
    c.gamma_multiply(a)
}

/// À appeler dans l'`Area` d'un dialogue : tant qu'il est là, le clavier et la souris sont à lui
/// (Tab tourne entre ses boutons, rien n'atteint l'éditeur dessous).
pub fn capture_input(ui: &Ui) {
    let layer = ui.layer_id();
    ui.ctx().memory_mut(|m| m.set_modal_layer(layer));
}

/// Entrée valide-t-elle le dialogue ? Non si un bouton a le focus : elle est alors pour lui
/// (« Annuler » choisi au clavier ne doit jamais supprimer).
pub fn enter_is_free(ctx: &Context) -> bool {
    ctx.memory(|m| m.focused()).is_none_or(|id| egui::text_edit::TextEditState::load(ctx, id).is_some())
}

/// L'anneau de focus de toute l'interface, dessiné en fin d'image autour de l'élément choisi au
/// clavier. Les zones de saisie (champs, éditeur, terminal) montrent déjà leur curseur.
pub fn focus_ring(ctx: &Context) {
    let Some(resp) = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)) else { return };
    if (resp.sense.senses_drag() && resp.rect.height() > 48.0) || egui::text_edit::TextEditState::load(ctx, resp.id).is_some() {
        return;
    }
    let clip = resp.interact_rect.expand(4.0);
    ctx.layer_painter(resp.layer_id).with_clip_rect(clip).rect_stroke(resp.rect.expand(1.5), 7.0, Stroke::new(1.5, theme::ACCENT_TEXT), egui::StrokeKind::Outside);
}

/// 0 → 1 quand `on` devient vrai (et retour), en 90 ms.
pub fn ease(ctx: &Context, id: Id, on: bool) -> f32 {
    ctx.animate_bool_with_time(id.with("ease"), on, 0.09)
}

/// Le cadre des menus : fond relevé, bordure fine, rayon 8, marge 6, ombre douce.
/// Comme `Response::on_hover_text`, le texte fait seulement quand la bulle s'affiche : une
/// liste qui pose une bulle sur chaque ligne ne formate plus des chemins à chaque image. Avec
/// un lecteur d'écran (le widget a un nœud d'accessibilité), le texte sert aussi de description :
/// fait tout de suite, comme avant.
pub fn tip(resp: Response, text: impl FnOnce() -> String) -> Response {
    if resp.ctx.has_accesskit_node(resp.id) {
        return resp.on_hover_text(text());
    }
    resp.on_hover_ui(|ui| {
        // Comme on_hover_text : la bulle ne rétrécit pas (egui #5167).
        ui.set_max_width(ui.spacing().tooltip_width);
        ui.add(egui::Label::new(text()));
    })
}

/// Case à cocher à la Bootstrap : carré arrondi, rempli de la couleur d'accent avec une coche
/// blanche quand elle est cochée, bord discret sinon (celle d'egui n'a qu'une coche sans
/// cadre). Même usage que `ui.checkbox` : la réponse est « changée » au clic.
pub fn checkbox(ui: &mut Ui, on: &mut bool, text: impl Into<egui::WidgetText>) -> Response {
    let text: egui::WidgetText = text.into();
    let galley = text.into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Button);
    let box_size = 16.0;
    let gap = 8.0;
    let size = egui::vec2(box_size + if galley.size().x > 0.0 { gap + galley.size().x } else { 0.0 }, galley.size().y.max(box_size + 2.0));
    let (rect, mut resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    if ui.is_rect_visible(rect) {
        let hot = ease(ui.ctx(), resp.id, resp.hovered());
        let b = egui::Rect::from_min_size(egui::pos2(rect.left(), rect.center().y - box_size / 2.0), egui::vec2(box_size, box_size));
        let p = ui.painter();
        if *on {
            p.rect(b, 4.0, theme::mix(theme::ACCENT, Color32::WHITE, 0.08 * hot), Stroke::new(1.0, theme::ACCENT), egui::StrokeKind::Inside);
            let c = b.center();
            p.add(egui::Shape::line(vec![c + egui::vec2(-4.0, 0.2), c + egui::vec2(-1.2, 3.0), c + egui::vec2(4.2, -2.8)], Stroke::new(1.8, Color32::WHITE)));
        } else {
            p.rect(b, 4.0, theme::FIELD, Stroke::new(1.0, theme::mix(theme::BORDER_STRONG, theme::ACCENT, 0.6 * hot)), egui::StrokeKind::Inside);
        }
        let color = ui.style().visuals.text_color();
        p.galley(egui::pos2(b.right() + gap, rect.center().y - galley.size().y / 2.0), galley, color);
    }
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CheckBox, ui.is_enabled(), *on, ""));
    resp
}

pub fn menu_frame() -> egui::Frame {
    egui::Frame::new().fill(theme::SOLID).stroke(Stroke::new(1.0, theme::BORDER_STRONG)).corner_radius(8).inner_margin(6).shadow(egui::Shadow {
        offset: [0, 10],
        blur: 30,
        spread: 0,
        color: Color32::from_black_alpha(128),
    })
}

pub struct Item<'a> {
    icon: Option<Icon>,
    label: &'a str,
    keys: &'a str,
    enabled: bool,
    checked: Option<bool>,
    submenu: bool,
    tone: Option<Tone>,
}

/// Le genre d'une action : il donne la couleur de son icône, la même dans tous les menus (les
/// bases ont le leur : `Tone` dans `tenet-dbui/src/menu.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Ouvre, montre, cherche, sélectionne.
    See,
    /// Ajoute, enregistre, lance.
    Add,
    /// Modifie, annule.
    Edit,
    /// Compare, historique, structure, analyse, IA.
    Structure,
    /// Envoie, récupère, installe.
    Transfer,
    /// Git, en tête de son sous-menu.
    Git,
    /// Copie, ferme, masque, règle : ne touche à aucun contenu.
    Plain,
    /// Détruit, arrête.
    Danger,
}

impl Tone {
    pub fn color(self) -> Color32 {
        match self {
            Tone::See => theme::ACCENT_TEXT,
            Tone::Add => theme::SUCCESS,
            Tone::Edit => theme::GOLD,
            Tone::Structure => theme::rgb(0xbb9af7),
            Tone::Transfer => theme::rgb(0x2ac3de),
            Tone::Git => theme::ORANGE,
            Tone::Plain => theme::MUTED,
            Tone::Danger => theme::DANGER,
        }
    }

    /// Le genre que dit l'icône seule. Une commande a le sien (`commands::tone`) : la même icône
    /// y sert à des actions différentes.
    pub fn of(icon: Icon) -> Tone {
        use Icon as I;
        match icon {
            I::Trash | I::DupDelete | I::Stop => Tone::Danger,
            I::Plus | I::FilePlus | I::Save | I::Play | I::RotateCw | I::Bolt | I::RowAbove | I::RowBelow | I::InsertBefore | I::InsertAfter => Tone::Add,
            I::Edit | I::Undo | I::Redo | I::Revert | I::Stash | I::Split | I::Merge | I::Pause => Tone::Edit,
            I::Compare | I::IjVcsDiff | I::History | I::GitBranch | I::IjCommit | I::Sparkle | I::Sparkles | I::Problems => Tone::Structure,
            I::Push | I::Pull => Tone::Transfer,
            I::IjGit => Tone::Git,
            I::Copy | I::Cut | I::Paste | I::Cross | I::EyeOff | I::Hide | I::Settings | I::Quit => Tone::Plain,
            _ => Tone::See,
        }
    }

    /// La teinte à donner à `icon`. Les icônes qui ont leurs propres couleurs les gardent, sauf
    /// celles qui sont en fait grises.
    pub fn paint(self, icon: Icon) -> Color32 {
        if icon.colored() && !matches!(icon, Icon::IjVcsDiff | Icon::IjFolder) { Color32::WHITE } else { self.color() }
    }
}

impl<'a> Item<'a> {
    pub fn new(label: &'a str) -> Self {
        Item { icon: None, label, keys: "", enabled: true, checked: None, submenu: false, tone: None }
    }
    pub fn icon(mut self, i: Option<Icon>) -> Self {
        self.icon = i;
        self
    }
    pub fn keys(mut self, k: &'a str) -> Self {
        self.keys = k;
        self
    }
    pub fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }
    pub fn checked(mut self, on: Option<bool>) -> Self {
        self.checked = on;
        self
    }
    pub fn submenu(mut self) -> Self {
        self.submenu = true;
        self
    }

    /// Le genre de l'action, quand l'icône seule ne le dit pas (`Tone::of`).
    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = Some(tone);
        self
    }

    /// La ligne d'une commande : son icône, sa couleur, son raccourci.
    pub fn command(self, cmd: crate::commands::Cmd) -> Self {
        self.icon(crate::commands::icon(cmd)).tone(crate::commands::tone(cmd)).keys(crate::commands::entry(cmd).keys())
    }

    /// Une ligne de 30 : icône 16, libellé, raccourci (ou ✓, ou ›) à droite.
    pub fn show(self, ui: &mut Ui) -> Response {
        let w = ui.available_width().max(ui.min_size().x);
        let (r, resp) = ui.allocate_exact_size(vec2(w, 30.0), if self.enabled { Sense::click() } else { Sense::hover() });
        let hot = self.enabled && (resp.hovered() || resp.has_focus());
        let t = ease(ui.ctx(), resp.id, hot);
        let tone = self.tone.or(self.icon.map(Tone::of));
        let pt = ui.painter();
        if t > 0.0 {
            let danger = self.icon.is_some() && tone == Some(Tone::Danger);
            pt.rect_filled(r, 5.0, if danger { alpha(theme::DANGER, 0.18) } else { theme::RAISE_2 }.gamma_multiply(t));
        }
        let fade = |c: Color32| {
            if self.enabled { c } else { c.gamma_multiply(0.4) }
        };
        let fg = fade(theme::TEXT);
        let y = r.center().y;
        let mut x = r.min.x + 10.0;
        if let Some(i) = self.icon {
            icons::paint(pt, i, Rect::from_min_size(pos2(x, y - 8.0), vec2(16.0, 16.0)), fade(tone.unwrap_or(Tone::See).paint(i)));
            x += 26.0;
        } else if self.checked.is_some() {
            x += 26.0;
        }
        let mut job = egui::text::LayoutJob::simple_singleline(self.label.to_string(), FontId::proportional(13.0), fg);
        job.wrap = egui::text::TextWrapping { max_width: r.max.x - x - 10.0 - 90.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
        let g = pt.layout_job(job);
        let gy = snap(ui.ctx(), y - g.size().y / 2.0);
        pt.galley(pos2(x, gy), g, fg);
        let right = r.max.x - 10.0;
        if self.submenu {
            icons::paint(pt, Icon::ChevronRight, Rect::from_center_size(pos2(right - 6.0, y), vec2(14.0, 14.0)), theme::mix(theme::DECOR, theme::TEXT, t));
        } else if !self.keys.is_empty() {
            pt.text(pos2(right, y), Align2::RIGHT_CENTER, crate::i18n::shortcut(self.keys), FontId::proportional(11.5), fade(theme::FAINT));
        }
        if self.checked == Some(true) {
            icons::paint(pt, Icon::MenuCheck, Rect::from_min_size(pos2(r.min.x + 10.0, y - 8.0), vec2(16.0, 16.0)), theme::ACCENT_TEXT);
        }
        resp
    }
}

/// Un séparateur : 1 px, 5 au-dessus et au-dessous, 4 depuis les bords.
pub fn sep(ui: &mut Ui) {
    let w = ui.available_width().max(ui.min_size().x);
    let (r, _) = ui.allocate_exact_size(vec2(w, 11.0), Sense::hover());
    ui.painter().hline(r.min.x + 4.0..=r.max.x - 4.0, ui.painter().round_to_pixel_center(r.center().y), Stroke::new(1.0, theme::BORDER));
}

/// Largeur fixe du contenu d'un menu.
pub fn width(ui: &mut Ui, w: f32) {
    ui.set_min_width(w);
    ui.set_max_width(w);
    ui.spacing_mut().item_spacing.y = 0.0;
}

/// Une touche (`Ctrl`, `P`) dessinée, son bord droit en `right` ; renvoie son rectangle.
pub fn key_cap(pt: &egui::Painter, right: f32, cy: f32, text: &str) -> Rect {
    let g = pt.layout_no_wrap(crate::i18n::key(text).to_string(), FontId::monospace(11.0), theme::MUTED);
    let r = Rect::from_min_size(pos2(right - g.size().x - 10.0, cy - 9.0), vec2(g.size().x + 10.0, 18.0));
    pt.rect(r, 4.0, alpha(Color32::WHITE, 0.04), Stroke::new(1.0, alpha(Color32::WHITE, 0.14)), StrokeKind::Inside);
    pt.galley(pos2(r.min.x + 5.0, snap(pt.ctx(), cy - g.size().y / 2.0)), g, theme::MUTED);
    r
}

/// Un raccourci en touches (« Ctrl-Maj-S » → trois touches), aligné à droite ; renvoie le bord
/// gauche. Les variantes (« F4 · Alt-J ») : seule la première est dessinée.
pub fn key_caps(pt: &egui::Painter, right: f32, cy: f32, keys: &str) -> f32 {
    let first = keys.split(" · ").next().unwrap_or(keys);
    let parts: Vec<&str> = if first.chars().count() > 1 { first.split('-').filter(|s| !s.is_empty()).collect() } else { vec![first] };
    let mut x = right;
    for k in parts.iter().rev() {
        x = key_cap(pt, x, cy, k).min.x - 3.0;
    }
    x + 3.0
}

/// Bouton d'icône discret : se remplit au survol (ou ouvert).
pub fn icon_button(ui: &mut Ui, rect: Rect, id: Id, icon: Icon, size: f32, open: bool) -> Response {
    let resp = ui.interact(rect, id, Sense::click());
    let h = ease(ui.ctx(), resp.id, resp.hovered() || open);
    if h > 0.0 {
        ui.painter().rect_filled(rect, 7.0, theme::RAISE_2.gamma_multiply(h));
    }
    icons::paint(ui.painter(), icon, Rect::from_center_size(rect.center(), vec2(size, size)), theme::mix(theme::MUTED, theme::TEXT, h));
    resp
}

fn fold_char(c: char) -> char {
    match c {
        'à' | 'â' | 'ä' | 'À' | 'Â' => 'a',
        'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' => 'e',
        'î' | 'ï' | 'Î' => 'i',
        'ô' | 'ö' | 'Ô' => 'o',
        'ù' | 'û' | 'ü' | 'Û' => 'u',
        'ç' | 'Ç' => 'c',
        c => c.to_ascii_lowercase(),
    }
}

/// Recherche floue (celle de csvfab) : chaque mot de `query` doit figurer dans `text`, ses lettres
/// dans l'ordre (casse et accents ignorés). Renvoie un score (débuts de mots, lettres contiguës,
/// début précoce comptent ; les trous retirent) et les indices des caractères trouvés.
pub fn fuzzy(query: &str, text: &str) -> Option<(i32, Vec<usize>)> {
    let t: Vec<char> = text.chars().map(fold_char).collect();
    let mut score = 0;
    let mut hits = Vec::new();
    for w in query.split_whitespace() {
        let w: Vec<char> = w.chars().map(fold_char).collect();
        let mut best: Option<(i32, Vec<usize>)> = None;
        for start in (0..t.len()).filter(|&i| t[i] == w[0]) {
            let mut idx = vec![start];
            let mut i = start + 1;
            for &c in &w[1..] {
                let Some(mut j) = (i..t.len()).find(|&j| t[j] == c) else {
                    break;
                };
                if j != i
                    && let Some(b) = (j..t.len()).find(|&k| t[k] == c && (k == 0 || !t[k - 1].is_alphanumeric()))
                {
                    j = b;
                }
                idx.push(j);
                i = j + 1;
            }
            if idx.len() < w.len() {
                continue;
            }
            let mut s = if start == 0 { 10 } else { 0 };
            for (k, &i) in idx.iter().enumerate() {
                if i == 0 || !t[i - 1].is_alphanumeric() {
                    s += 8;
                }
                if k > 0 {
                    let gap = i - idx[k - 1] - 1;
                    s += if gap == 0 { 6 } else { -(gap.min(6) as i32) };
                }
            }
            if best.as_ref().is_none_or(|b| s > b.0) {
                best = Some((s, idx));
            }
        }
        let (s, idx) = best?;
        score += s;
        hits.extend(idx);
    }
    hits.sort_unstable();
    hits.dedup();
    Some((score - t.len() as i32 / 8, hits))
}

/// `text` avec les caractères `hits` en demi-gras accentué.
pub fn highlighted(text: &str, hits: &[usize], size: f32, base: Color32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let mut run = String::new();
    let mut run_hit = false;
    let fmt = |hit: bool| egui::text::TextFormat::simple(if hit { semibold(size) } else { FontId::proportional(size) }, if hit { theme::ACCENT_TEXT } else { base });
    for (ci, ch) in text.chars().enumerate() {
        let hit = hits.binary_search(&ci).is_ok();
        if hit != run_hit && !run.is_empty() {
            job.append(&run, 0.0, fmt(run_hit));
            run.clear();
        }
        run_hit = hit;
        run.push(ch);
    }
    job.append(&run, 0.0, fmt(run_hit));
    job
}

/// Ctrl-molette : des crans de zoom entiers. Une molette donne un cran par cran (±1) ; un pavé
/// tactile ou une molette fine envoient des dizaines de petits pas par geste, qui s'ajoutent
/// dans `acc` : un cran tous les 40 points. Sans ce cumul, chaque événement valait un cran, le
/// zoom s'emballait jusqu'à sa borne et oscillait sur les pas de sens contraire.
pub fn zoom_steps(acc: &mut f32, unit: egui::MouseWheelUnit, dy: f32) -> i32 {
    let step = match unit {
        egui::MouseWheelUnit::Point => 40.0,
        _ => 1.0,
    };
    // Changement de sens : on repart de zéro (pas de cran fantôme dû au reste).
    if *acc != 0.0 && acc.signum() != dy.signum() {
        *acc = 0.0;
    }
    *acc += dy;
    let n = (*acc / step).trunc();
    *acc -= n * step;
    n as i32
}

/// Croix de fermeture : deux traits à bouts ronds, `half` du centre à chaque pointe.
pub fn close_cross(pt: &egui::Painter, c: egui::Pos2, half: f32, color: egui::Color32) {
    let w = 1.4;
    let stroke = egui::Stroke::new(w, color);
    for (a, b) in [(egui::vec2(-half, -half), egui::vec2(half, half)), (egui::vec2(-half, half), egui::vec2(half, -half))] {
        pt.line_segment([c + a, c + b], stroke);
        pt.circle_filled(c + a, w / 2.0, color);
        pt.circle_filled(c + b, w / 2.0, color);
    }
}

/// Bouton de dialogue à sa taille : « danger » en rouge (suppression), sinon discret.
pub fn action_button(ui: &mut Ui, text: &str, danger: bool) -> Response {
    let g = ui.painter().layout_no_wrap(text.to_string(), medium(13.0), theme::TEXT);
    let (r, resp) = ui.allocate_exact_size(egui::vec2(g.size().x + 28.0, 32.0), egui::Sense::click());
    let h = ease(ui.ctx(), resp.id, resp.hovered());
    let (fill, color) = if danger {
        (theme::mix(theme::mix(theme::RAISE, theme::DANGER, 0.55), theme::DANGER, 0.3 * h), Color32::WHITE)
    } else {
        (theme::mix(theme::RAISE, theme::RAISE_2, h), theme::TEXT)
    };
    ui.painter().rect_filled(r, 7.0, fill);
    if !danger {
        ui.painter().rect_stroke(r, 7.0, egui::Stroke::new(1.0, theme::BORDER_STRONG), egui::StrokeKind::Inside);
    }
    ui.painter().galley_with_override_text_color(egui::pos2(r.center().x - g.size().x / 2.0, r.center().y - g.size().y / 2.0), g, color);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Un filet en dégradé de `a` vers `b`, qui s'efface vers la droite.
pub fn gradient_rule(painter: &egui::Painter, r: egui::Rect, a: Color32, b: Color32) {
    let mut mesh = egui::Mesh::default();
    let n = 24;
    for k in 0..=n {
        let f = k as f32 / n as f32;
        let x = r.left() + r.width() * f;
        let al = (1.0 - f * 0.85).clamp(0.0, 1.0) * 0.8;
        let c = alpha(crate::theme::mix(a, b, f), al);
        mesh.colored_vertex(egui::pos2(x, r.top()), c);
        mesh.colored_vertex(egui::pos2(x, r.bottom()), c);
        if k > 0 {
            let i = (2 * k) as u32;
            mesh.add_triangle(i - 2, i - 1, i);
            mesh.add_triangle(i - 1, i + 1, i);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// Une barre en dégradé franc par les couleurs `stops`, à pleine opacité sur toute sa largeur
/// (contrairement à [`gradient_rule`], qui s'efface).
pub fn gradient_bar(painter: &egui::Painter, r: egui::Rect, stops: &[Color32]) {
    if stops.is_empty() {
        return;
    }
    let mut mesh = egui::Mesh::default();
    let n = 32;
    for k in 0..=n {
        let f = k as f32 / n as f32;
        let pos = f * (stops.len() - 1) as f32;
        let i = (pos.floor() as usize).min(stops.len() - 1);
        let j = (i + 1).min(stops.len() - 1);
        let c = crate::theme::mix(stops[i], stops[j], pos - i as f32);
        let x = r.left() + r.width() * f;
        mesh.colored_vertex(egui::pos2(x, r.top()), c);
        mesh.colored_vertex(egui::pos2(x, r.bottom()), c);
        if k > 0 {
            let i = (2 * k) as u32;
            mesh.add_triangle(i - 2, i - 1, i);
            mesh.add_triangle(i - 1, i + 1, i);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}


/// La flèche des listes déroulantes : un chevron, jamais le triangle plein d'egui.
pub fn combo_chevron(ui: &egui::Ui, rect: egui::Rect, visuals: &egui::style::WidgetVisuals, _open: bool) {
    crate::icons::paint(ui.painter(), crate::icons::Icon::ChevronDown, egui::Rect::from_center_size(rect.center(), egui::vec2(13.0, 13.0)), visuals.fg_stroke.color);
}

/// Un rectangle arrondi rempli d'un dégradé vertical (`top` → `bottom`).
pub fn rounded_vgradient(painter: &egui::Painter, r: egui::Rect, radius: f32, top: Color32, bottom: Color32) {
    let mut pts = Vec::new();
    egui::epaint::tessellator::path::rounded_rectangle(&mut pts, egui::epaint::RoundedRect::new(r, radius));
    if pts.len() < 3 {
        return;
    }
    let color = |y: f32| top.lerp_to_gamma(bottom, ((y - r.min.y) / r.height().max(1.0)).clamp(0.0, 1.0));
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(r.center(), color(r.center().y));
    for p in &pts {
        mesh.colored_vertex(*p, color(p.y));
    }
    let n = pts.len() as u32;
    for k in 0..n {
        mesh.add_triangle(0, 1 + k, 1 + (k + 1) % n);
    }
    painter.add(mesh);
}

/// Le contour d'un rectangle arrondi, coloré point par point (`color(point, cadre)`).
pub fn gradient_ring(painter: &egui::Painter, r: egui::Rect, radius: f32, width: f32, color: impl Fn(egui::Pos2, egui::Rect) -> Color32 + Send + Sync + 'static) {
    let mut pts = Vec::new();
    let inner = r.shrink(width / 2.0);
    egui::epaint::tessellator::path::rounded_rectangle(&mut pts, egui::epaint::RoundedRect::new(inner, (radius - width / 2.0).max(0.0)));
    let stroke = egui::epaint::PathStroke::new_uv(width, move |b, p| color(p, b));
    painter.add(egui::epaint::PathShape::closed_line(pts, stroke));
}

/// Une lueur qui monte du bas : transparente en haut, et fondue sur les côtés (pas de bord net).
pub fn glow_up(painter: &egui::Painter, r: egui::Rect, color: Color32) {
    let xs = [0.0, 0.3, 0.7, 1.0];
    let ax = [0.0, 1.0, 1.0, 0.0];
    let mut mesh = egui::Mesh::default();
    for (row, y) in [r.min.y, r.max.y].into_iter().enumerate() {
        for (k, fx) in xs.iter().enumerate() {
            let c = if row == 0 { Color32::TRANSPARENT } else { color.gamma_multiply(ax[k]) };
            mesh.colored_vertex(egui::pos2(r.min.x + fx * r.width(), y), c);
        }
    }
    for k in 0..3u32 {
        mesh.add_triangle(k, k + 1, 4 + k);
        mesh.add_triangle(k + 1, 4 + k + 1, 4 + k);
    }
    painter.add(mesh);
}

/// Un halo en demi-ellipse posé sur `base` (centre du bas) : nul aux extrémités, haut de
/// `height` au centre. Il s'efface vers le haut et vers les bouts, sans contour visible.
pub fn glow_ellipse(painter: &egui::Painter, base: egui::Pos2, half: f32, height: f32, color: Color32) {
    const N: u32 = 32;
    // Rangées : (fraction de la hauteur, intensité) ; la lumière décroît vite en montant.
    const ROWS: [(f32, f32); 4] = [(0.0, 1.0), (0.3, 0.45), (0.65, 0.12), (1.0, 0.0)];
    let mut mesh = egui::Mesh::default();
    for k in 0..=N {
        let t = k as f32 / N as f32 * 2.0 - 1.0;
        let x = base.x + t * half;
        let profile = (1.0 - t * t).max(0.0);
        let h = height * profile.sqrt();
        for (fy, i) in ROWS {
            mesh.colored_vertex(egui::pos2(x, base.y - h * fy), color.gamma_multiply(i * profile));
        }
    }
    let n = ROWS.len() as u32;
    for k in 0..N {
        for row in 0..n - 1 {
            let (a, b) = (k * n + row, (k + 1) * n + row);
            mesh.add_triangle(a, a + 1, b);
            mesh.add_triangle(b, a + 1, b + 1);
        }
    }
    painter.add(mesh);
}

/// Le pavé tactile dans les listes (explorateur, panneaux, résultats) : la vitesse et l'élan de
/// l'éditeur. egui y fait défiler du mouvement brut des doigts, qui s'arrête net au lâcher :
/// l'explorateur avançait 2,5 fois moins vite que le texte. L'éditeur lit lui-même les
/// événements et ignore `smooth_scroll_delta`, que seules les listes consomment.
#[derive(Default)]
pub struct PadScroll {
    velocity: egui::Vec2,
    coast: egui::Vec2,
    last: Option<std::time::Instant>,
}

impl PadScroll {
    /// À appeler au début de l'image, avant les listes.
    pub fn apply(&mut self, ctx: &egui::Context, speed: f32, inertia: bool) {
        let now = std::time::Instant::now();
        let mut extra = egui::Vec2::ZERO;
        let mut moved = false;
        let events: Vec<(egui::MouseWheelUnit, egui::Vec2, egui::TouchPhase, egui::Modifiers)> =
            ctx.input(|i| i.events.iter().filter_map(|e| if let egui::Event::MouseWheel { unit, delta, phase, modifiers, .. } = e { Some((*unit, *delta, *phase, *modifiers)) } else { None }).collect());
        for (unit, delta, phase, modifiers) in events {
            if modifiers.command {
                continue;
            }
            if unit != egui::MouseWheelUnit::Point {
                // Une molette reprend la main : plus d'élan.
                self.coast = egui::Vec2::ZERO;
                continue;
            }
            moved = true;
            let delta = if modifiers.shift { egui::vec2(delta.y, delta.x) } else { delta };
            let d = delta * speed;
            extra += d - delta;
            match phase {
                egui::TouchPhase::Start => {
                    self.velocity = egui::Vec2::ZERO;
                    self.coast = egui::Vec2::ZERO;
                }
                egui::TouchPhase::Move => {
                    self.coast = egui::Vec2::ZERO;
                    if let Some(last) = self.last {
                        let dt = now.duration_since(last).as_secs_f32().clamp(0.004, 0.1);
                        self.velocity = self.velocity * 0.6 + (d / dt) * 0.4;
                    }
                }
                egui::TouchPhase::End | egui::TouchPhase::Cancel => {
                    let fresh = self.last.is_some_and(|l| now.duration_since(l).as_secs_f32() < 0.06);
                    if inertia && fresh && self.velocity.length() > 120.0 {
                        self.coast = self.velocity;
                    }
                    self.velocity = egui::Vec2::ZERO;
                }
            }
            self.last = Some(now);
        }
        // Élan : décroît en ~0,3 s, comme dans l'éditeur.
        if !moved && self.coast != egui::Vec2::ZERO {
            let dt = ctx.input(|i| i.stable_dt).clamp(0.001, 0.05);
            extra += self.coast * dt;
            self.coast *= (-dt / 0.32).exp();
            if self.coast.length() < 40.0 {
                self.coast = egui::Vec2::ZERO;
            } else {
                ctx.request_repaint();
            }
        }
        if extra != egui::Vec2::ZERO {
            ctx.input_mut(|i| i.smooth_scroll_delta += extra);
        }
    }
}

#[cfg(test)]
mod pad_tests {
    use super::PadScroll;

    fn wheel(dy: f32, phase: egui::TouchPhase) -> egui::Event {
        egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, dy), phase, modifiers: egui::Modifiers::NONE, source: egui::MouseWheelSource::Wheel }
    }

    /// Une image : les événements donnés, ce que les listes reçoivent à faire défiler.
    fn frame(ctx: &egui::Context, pad: &mut PadScroll, t: f64, events: Vec<egui::Event>) -> f32 {
        let mut got = 0.0;
        let raw = egui::RawInput { time: Some(t), events, ..Default::default() };
        ctx.run_ui(raw, |ui| {
            pad.apply(ui.ctx(), 2.5, true);
            got = ui.input(|i| i.smooth_scroll_delta.y);
        }).textures_delta.clear();
        got
    }

    #[test]
    fn trackpad_lists_get_editor_speed_and_coast() {
        let ctx = egui::Context::default();
        let mut pad = PadScroll::default();
        let mut moved = 0.0;
        let mut t = 0.0;
        moved += frame(&ctx, &mut pad, t, vec![wheel(0.0, egui::TouchPhase::Start)]);
        for _ in 0..10 {
            t += 0.016;
            std::thread::sleep(std::time::Duration::from_millis(16));
            moved += frame(&ctx, &mut pad, t, vec![wheel(-10.0, egui::TouchPhase::Move)]);
        }
        // Dix pas de 10 points : 250 points, comme dans l'éditeur (vitesse 2,5).
        assert!((moved + 250.0).abs() < 30.0, "{moved}");
        t += 0.016;
        frame(&ctx, &mut pad, t, vec![wheel(0.0, egui::TouchPhase::End)]);
        // Après le lâcher, l'élan continue dans le même sens, puis s'arrête.
        let mut coast = 0.0;
        for _ in 0..120 {
            t += 0.016;
            coast += frame(&ctx, &mut pad, t, Vec::new());
        }
        assert!(coast < -50.0, "élan {coast}");
        t += 0.016;
        assert_eq!(frame(&ctx, &mut pad, t, Vec::new()), 0.0);
    }
}

/// Un sélecteur segmenté compact (barre d'état) : les libellés côte à côte dans un cadre de
/// champ, le segment choisi en accent. Renvoie le segment cliqué s'il n'était pas déjà choisi.
pub fn segments(ui: &mut Ui, id: Id, labels: &[&str], current: usize) -> Option<usize> {
    let font = medium(11.5);
    let pad = 9.0;
    let h = 20.0;
    let widths: Vec<f32> = labels.iter().map(|l| ui.painter().layout_no_wrap(l.to_string(), font.clone(), theme::TEXT).size().x + 2.0 * pad).collect();
    let (r, _) = ui.allocate_exact_size(vec2(widths.iter().sum::<f32>() + 4.0, h), Sense::hover());
    let pt = ui.painter().clone();
    pt.rect(r, 6.0, theme::FIELD, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
    let mut x = r.min.x + 2.0;
    let mut hit = None;
    for (k, (l, w)) in labels.iter().zip(&widths).enumerate() {
        let cell = Rect::from_min_size(pos2(x, r.min.y + 2.0), vec2(*w, h - 4.0));
        x += w;
        let resp = ui.interact(cell, id.with(k), Sense::click());
        let on = k == current;
        let hov = ease(ui.ctx(), resp.id, resp.hovered() && !on);
        if on {
            pt.rect_filled(cell, 4.0, theme::mix(theme::RAISE_2, theme::ACCENT, 0.35));
        } else if hov > 0.0 {
            pt.rect_filled(cell, 4.0, theme::RAISE.gamma_multiply(hov));
        }
        let color = if on { theme::TEXT } else { theme::mix(theme::MUTED, theme::TEXT, hov) };
        pt.text(cell.center(), Align2::CENTER_CENTER, *l, font.clone(), color);
        if !on && resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            hit = Some(k);
        }
    }
    hit
}
