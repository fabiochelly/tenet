//! La vue « TODO » du panneau de gauche : les TODO, FIXME, XXX, HACK de tout le projet,
//! groupés par fichier. Un parcours complet en arrière-plan (au premier affichage, puis sur
//! demande ou quand la vue revient après 30 s), et les onglets ouverts relus à chaque
//! modification tant que la vue est affichée : la liste suit la frappe sans tout relire.

use super::*;
use tenet_core::todo::{Todo, todos};

#[derive(Default)]
pub(super) struct TodoState {
    /// Fichier (absolu) → ses TODO.
    files: Arc<Mutex<BTreeMap<PathBuf, Vec<Todo>>>>,
    scanning: Arc<Mutex<bool>>,
    last_scan: Option<Instant>,
    /// Version de chaque onglet déjà relue.
    seen: HashMap<PathBuf, u64>,
    collapsed: HashSet<PathBuf>,
    /// Durée du dernier parcours complet, en ms.
    ms: Arc<Mutex<u64>>,
}

const EXTS: &[&str] = &["php", "phtml", "inc", "py", "pyi", "js", "mjs", "cjs", "jsx", "ts", "tsx", "mts", "css", "scss", "html", "htm", "twig", "sql", "sh", "rs", "go", "java", "c", "h", "cpp", "rb", "lua", "yml", "yaml", "toml", "ini", "conf", "md"];

impl App {
    fn todo_scan(&mut self, ctx: &egui::Context) {
        if std::mem::replace(&mut *self.todo.scanning.lock().unwrap(), true) {
            return;
        }
        self.todo.last_scan = Some(Instant::now());
        self.todo.seen.clear();
        let (files, scanning, ms, ctx, root, settings) = (self.todo.files.clone(), self.todo.scanning.clone(), self.todo.ms.clone(), ctx.clone(), self.root.clone(), self.settings.clone());
        let excluded = self.excluded.clone();
        std::thread::Builder::new()
            .name("tenet-todo".into())
            .spawn(move || {
                let started = Instant::now();
                let list = crate::search::code_files(&root, &settings, EXTS);
                let found: Mutex<BTreeMap<PathBuf, Vec<Todo>>> = Mutex::new(BTreeMap::new());
                let next = std::sync::atomic::AtomicUsize::new(0);
                let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
                std::thread::scope(|s| {
                    for _ in 0..workers {
                        s.spawn(|| {
                            while let Some(p) = list.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                                if excluded.iter().any(|d| p.starts_with(d)) {
                                    continue;
                                }
                                let Ok(meta) = std::fs::metadata(p) else { continue };
                                if meta.len() > 2 << 20 {
                                    continue;
                                }
                                let Ok(text) = std::fs::read_to_string(p) else { continue };
                                let t = todos(&text);
                                if !t.is_empty() {
                                    found.lock().unwrap().insert(p.clone(), t);
                                }
                            }
                        });
                    }
                });
                *files.lock().unwrap() = found.into_inner().unwrap();
                *ms.lock().unwrap() = started.elapsed().as_millis() as u64;
                *scanning.lock().unwrap() = false;
                ctx.request_repaint();
            })
            .ok();
    }

    /// Relit les onglets modifiés depuis la dernière image (vue affichée seulement).
    fn todo_refresh_tabs(&mut self) {
        for tab in &self.tabs {
            let Tab::Editor(e) = tab else { continue };
            let Some(p) = &e.doc.path else { continue };
            if self.todo.seen.get(p) == Some(&e.doc.version()) {
                continue;
            }
            self.todo.seen.insert(p.clone(), e.doc.version());
            // Comme le parcours : pas au-delà de 2 Mo (relu en entier à chaque frappe sinon).
            if e.doc.rope.len_bytes() > 2 << 20 {
                continue;
            }
            let found = todos(&e.doc.rope.to_string());
            let mut files = self.todo.files.lock().unwrap();
            if found.is_empty() {
                files.remove(p);
            } else {
                files.insert(p.clone(), found);
            }
        }
    }

    pub(super) fn todo_view(&mut self, ctx: &egui::Context, ui: &mut Ui) {
        if self.todo.last_scan.is_none_or(|t| t.elapsed() > Duration::from_secs(30)) {
            self.todo_scan(ctx);
        }
        self.todo_refresh_tabs();
        let scanning = *self.todo.scanning.lock().unwrap();
        // Lu sous le verrou, sans copie : des dizaines de milliers de TODO à chaque image
        // coûtaient plus que l'image entière. Le parcours ne le prend qu'un instant, à la fin.
        let shared = self.todo.files.clone();
        let files = shared.lock().unwrap();
        let total: usize = files.values().map(Vec::len).sum();
        let title = if scanning { t("TODO…").to_string() } else { tr!("TODO ({})", total) };
        match Self::side_head(ctx, ui, &title, &[(Icon::IjRefresh, t("Relire le projet")), (Icon::IjCollapseAll, t("Tout replier"))]) {
            Some(0) => self.todo_scan(ctx),
            Some(1) => self.todo.collapsed = files.keys().cloned().collect(),
            _ => {}
        }
        if files.is_empty() {
            ui.add_space(10.0);
            let msg = if scanning { t("Recherche des TODO…") } else { t("Aucun TODO ni FIXME dans le projet") };
            ui.label(RichText::new(format!("   {msg}")).color(theme::FAINT));
            return;
        }
        let root = self.root.clone();
        let mut open: Option<(PathBuf, usize, usize)> = None;
        let mut toggle: Option<PathBuf> = None;
        // Les rangées à plat (fichier, puis ses TODO s'il est déplié) : seules les visibles sont
        // dessinées.
        let mut rows: Vec<(&PathBuf, &Vec<Todo>, Option<usize>)> = Vec::new();
        for (path, list) in files.iter() {
            rows.push((path, list, None));
            if !self.todo.collapsed.contains(path) {
                rows.extend((0..list.len()).map(|k| (path, list, Some(k))));
            }
        }
        ui.spacing_mut().item_spacing.y = 1.0;
        egui::ScrollArea::vertical().id_salt("side-todo").auto_shrink([false, false]).show_rows(ui, 26.0, rows.len(), |ui, range| {
            for &(path, list, k) in &rows[range] {
                let Some(k) = k else {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let dir = path.strip_prefix(&root).ok().and_then(|p| p.parent()).map(|d| d.display().to_string()).unwrap_or_default();
                    let n = list.len().to_string();
                    let collapsed = self.todo.collapsed.contains(path);
                    let resp = Self::side_row(ctx, ui, 14.0, Some(icons::file_icon(&name)), &name, &dir, Some((&n, theme::MUTED)), false);
                    icons::paint(ui.painter(), if collapsed { Icon::ChevronRight } else { Icon::ChevronDown }, Rect::from_center_size(pos2(resp.rect.min.x + 14.0, resp.rect.center().y), vec2(11.0, 11.0)), theme::FAINT);
                    if resp.clicked() {
                        toggle = Some(path.clone());
                    }
                    continue;
                };
                let td = &list[k];
                let resp = Self::side_row(ctx, ui, 74.0, None, &td.text, &format!("{}", td.line + 1), None, false);
                // Le mot clé en pastille, avant le texte.
                let color = match td.kind {
                    "FIXME" | "BUG" => theme::DANGER,
                    "XXX" | "HACK" => theme::WARNING,
                    _ => theme::ACCENT_TEXT,
                };
                let pt = ui.painter();
                let g = pt.layout_no_wrap(td.kind.to_string(), widgets::semibold(9.5), color);
                let r = Rect::from_min_size(pos2(resp.rect.min.x + 40.0, resp.rect.center().y - 8.0), vec2(g.size().x + 8.0, 16.0));
                pt.rect_filled(r, 4.0, crate::widgets::alpha(color, 0.14));
                pt.galley(pos2(r.min.x + 4.0, r.center().y - g.size().y / 2.0), g, color);
                if resp.clicked() {
                    open = Some((path.clone(), td.line, td.col));
                }
            }
        });
        drop(files);
        if let Some(p) = toggle
            && !self.todo.collapsed.remove(&p)
        {
            self.todo.collapsed.insert(p);
        }
        if let Some((p, line, col)) = open {
            self.open(ctx, &p, Some((line, col)));
        }
    }
}
