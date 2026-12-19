//! Repliage : les régions repliables viennent de l'arbre syntaxique (blocs entre accolades,
//! tableaux, listes d'arguments, commentaires sur plusieurs lignes, blocs Python, éléments HTML).

use crate::Language;
use ropey::Rope;
use tree_sitter::{Node, Point, Tree};

/// La fin d'un nœud, telle que l'arbre la donne, ou corrigée : dans un gros fichier, l'arbre ne
/// couvre qu'une fenêtre et un bloc qui la dépasse y finit à son bord (voir `window::Whole::end_of`).
pub type EndOf<'a> = &'a dyn Fn(Node) -> Point;

fn tree_end(node: Node) -> Point {
    node.end_position()
}

/// Catégories de régions, par ordre de préférence quand plusieurs commencent sur la même ligne.
#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
enum Rank {
    Other,
    Bracket,
    PythonBlock,
}

/// Dernière ligne de la région repliable qui commence sur `line` (la ligne reste visible, les
/// suivantes jusqu'à celle-ci comprise sont cachées).
pub fn fold_end(tree: &Tree, line: usize) -> Option<usize> {
    fold_end_with(tree, line, &tree_end)
}

/// Comme `fold_end`, la fin des nœuds donnée par `end_of`.
pub fn fold_end_with(tree: &Tree, line: usize, end_of: EndOf) -> Option<usize> {
    let mut best: Option<(Rank, usize)> = None;
    visit(tree.root_node(), line, &mut best, end_of);
    best.map(|(_, end)| end).filter(|&end| end > line)
}

fn consider(node: Node, line: usize, best: &mut Option<(Rank, usize)>, end_of: EndOf) {
    let first = node.kind().chars().next().unwrap_or(' ');
    // Un bloc Python commence à la ligne suivante : on le rattache à la ligne d'en-tête.
    let mut cursor = node.walk();
    let block = node.children(&mut cursor).find(|c| c.kind() == "block" && c.start_position().row > line);
    let (rank, end) = if let Some(b) = block {
        (Rank::PythonBlock, end_of(b).row)
    } else if matches!(first, '{' | '[' | '(') || node.child(0).is_some_and(|c| matches!(c.kind(), "{" | "[" | "(")) {
        if node.start_position().row != line {
            return;
        }
        (Rank::Bracket, closing_row(end_of(node)))
    } else {
        if node.start_position().row != line {
            return;
        }
        (Rank::Other, closing_row(end_of(node)))
    };
    if end <= line {
        return;
    }
    if best.is_none_or(|(r, e)| rank > r || (rank == r && end > e)) {
        *best = Some((rank, end));
    }
}

/// Dernière ligne d'un nœud qui finit en `end` ; en colonne 0 (fin de ligne incluse), la précédente.
fn closing_row(end: Point) -> usize {
    if end.column == 0 && end.row > 0 { end.row - 1 } else { end.row }
}

/// Les nœuds qui touchent `line`, en profondeur d'abord et dans l'ordre du texte. Sans
/// récursion : un fichier imbriqué sur des milliers de niveaux (JSON généré) ferait déborder la
/// pile.
fn visit(node: Node, line: usize, best: &mut Option<(Rank, usize)>, end_of: EndOf) {
    let mut stack = vec![node];
    let mut cursor = node.walk();
    let mut children = Vec::new();
    while let Some(n) = stack.pop() {
        children.clear();
        // Droit au premier enfant qui atteint la ligne : un fichier de milliers de fonctions
        // à plat ferait passer chaque ligne affichée sur tous les frères qui la précèdent.
        cursor.reset(n);
        if cursor.goto_first_child_for_point(tree_sitter::Point::new(line, 0)).is_some() {
            loop {
                let child = cursor.node();
                let (s, e) = (child.start_position().row, child.end_position().row);
                if s > line {
                    break;
                }
                if e >= line {
                    children.push(child);
                }
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
        }
        // À l'envers sur la pile : le premier enfant sort le premier.
        for &child in children.iter().rev() {
            stack.push(child);
        }
        // L'ordre de la version récursive : chaque enfant est examiné avant ses descendants,
        // et ses frères après eux. `consider` au dépilement le respecte.
        if n != node {
            let (s, e) = (n.start_position().row, n.end_position().row);
            if s == line && e > line {
                consider(n, line, best, end_of);
            }
        }
    }
}

/// Ligne d'ouverture de la plus petite région repliable qui contient `line` (Ctrl-moins).
pub fn enclosing_fold_start(tree: &Tree, line: usize) -> Option<usize> {
    enclosing_fold_start_with(tree, line, &tree_end)
}

/// Comme `enclosing_fold_start`, la fin des nœuds donnée par `end_of`.
pub fn enclosing_fold_start_with(tree: &Tree, line: usize, end_of: EndOf) -> Option<usize> {
    let point = tree_sitter::Point::new(line, 0);
    let mut node = tree.root_node().descendant_for_point_range(point, tree_sitter::Point::new(line, usize::MAX))?;
    loop {
        let start = node.start_position().row;
        if node.parent().is_none() {
            return None;
        }
        if start < line || end_of(node).row > line {
            // La région de la ligne d'ouverture de ce nœud doit couvrir `line`.
            if let Some(end) = fold_end_with(tree, start, end_of)
                && end >= line
                && start <= line
                && (start < line || end > line)
            {
                return Some(start);
            }
        }
        node = node.parent()?;
    }
}

/// Erreurs de syntaxe : nœuds ERROR et éléments manquants. Plages en octets.
///
/// Les grammaires Tree-sitter ne connaissent pas tout ce que leur langage accepte : là où une
/// forme valide est connue pour les faire trébucher (voir `grammar_gap`), l'erreur est écartée.
/// Ce qui est réellement faux (bloc non fermé, mot en trop…) reste signalé.
pub fn syntax_errors(tree: &Tree, lang: Language, rope: &Rope, limit: usize) -> Vec<(std::ops::Range<usize>, String)> {
    let mut out = Vec::new();
    let mut stack = vec![(tree.root_node(), false)];
    while let Some((node, quiet)) = stack.pop() {
        if out.len() >= limit {
            break;
        }
        if quiet && node.is_error() {
            continue;
        }
        if node.is_missing() {
            out.push((node.start_byte()..node.end_byte(), format!("Syntaxe : « {} » manquant", node.kind())));
            continue;
        }
        if node.is_error() {
            if !grammar_gap(lang, node, rope) {
                out.push((node.start_byte()..node.end_byte(), "Erreur de syntaxe".to_string()));
            }
            continue;
        }
        if node.has_error() {
            let quiet = quiet || unchecked(lang, node.kind());
            let mut cursor = node.walk();
            let children: Vec<Node> = node.children(&mut cursor).collect();
            stack.extend(children.into_iter().rev().map(|c| (c, quiet)));
        }
    }
    out.sort_by_key(|(r, _)| r.start);
    out
}

/// Un nœud dont le contenu n'est pas jugé : ses erreurs sont celles de la grammaire, pas du code.
/// - Bash : la grammaire ne connaît pas toutes les formes de `${…}` (calcul dans une sous-chaîne
///   `${f:i++%10:1}`, parenthèses dans `${X:+ (texte)}`) ; dans une chaîne entre guillemets ou un
///   `${…}`, rien d'autre ne peut être faux (un guillemet ou une accolade non fermés restent
///   signalés plus haut dans l'arbre). De même dans le corps d'un document en ligne (`<<EOF`),
///   où la grammaire lit `$((a%60))` comme `$(` suivi d'un sous-shell.
/// - Pascal : l'assembleur d'un bloc `asm … end` (étiquettes `@Boucle:`, adressages `[EDX+ECX*4]`)
///   n'est pas décrit par la grammaire ; le `end` qui le ferme l'est.
fn unchecked(lang: Language, kind: &str) -> bool {
    match lang {
        Language::Bash => matches!(kind, "expansion" | "string" | "heredoc_body"),
        Language::Pascal => kind == "asmBody",
        _ => false,
    }
}

/// Le début du texte d'un nœud (au plus `max` octets).
fn head(rope: &Rope, node: Node, max: usize) -> String {
    let len = rope.len_bytes();
    let a = node.start_byte().min(len);
    let b = node.end_byte().min(len).min(a + max);
    rope.slice(rope.byte_to_char(a)..rope.byte_to_char(b)).to_string()
}

/// Le premier mot de `s` (lettres, chiffres, `_`) et ce qui le suit.
fn word(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    let end = s.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(s.len());
    s.split_at(end)
}

/// Une erreur de la grammaire sur une forme que le langage accepte (grammaire incomplète ou
/// fautive, voir chaque cas) : à écarter.
fn grammar_gap(lang: Language, node: Node, rope: &Rope) -> bool {
    match lang {
        Language::Pascal => pascal_gap(node, rope),
        Language::Html => html_gap(node, rope),
        Language::Ini => ini_gap(node),
        Language::Rust => rust_gap(node, rope),
        Language::Nginx => nginx_gap(node, rope),
        Language::Bash => heredoc_gap(node, rope),
        _ => false,
    }
}

/// Bash : `$((a%60))` dans le corps d'un document en ligne (`cat <<EOF`) est lu par la
/// grammaire comme `$(` suivi d'un sous-shell, et toute la commande devient une erreur. Le corps
/// d'un document en ligne n'est que du texte et des expansions : si le document est fermé par
/// son délimiteur, il n'y a rien à signaler.
fn heredoc_gap(node: Node, rope: &Rope) -> bool {
    // `cat <<EOF` entier dans l'erreur, ou seulement `<<EOF` (la commande juste avant).
    let Some(start) = (0..3).filter_map(|i| node.child(i)).find(|c| c.kind() == "heredoc_start") else { return false };
    let delimiter = head(rope, start, 256);
    let delimiter = delimiter.trim_matches(['\'', '"', '\\']);
    // L'erreur peut avaler la suite du fichier : le délimiteur est cherché dans ses lignes.
    let body = head(rope, node, 64 * 1024);
    !delimiter.is_empty() && body.lines().skip(1).any(|l| l.trim() == delimiter)
}

/// nginx : la valeur d'une directive est un mot quelconque pour nginx ; la grammaire en type
/// certaines (nombres, durées…) et trébuche sur les autres (`fastcgi_pass 127.0.0.1:9000;`,
/// `resolver 1.1.1.1 valid=30s;`). Une erreur prise dans les valeurs d'une directive, sur une
/// ligne et sans `;` ni accolade, n'en est pas une ; une directive non terminée le reste.
fn nginx_gap(node: Node, rope: &Rope) -> bool {
    if !node.parent().is_some_and(|p| matches!(p.kind(), "attribute" | "directive")) || node.end_byte() - node.start_byte() > 512 {
        return false;
    }
    let text = head(rope, node, 512);
    !text.contains(['\n', ';', '{', '}'])
}

/// Pascal (Delphi, Free Pascal) : formes courantes que tree-sitter-pascal ne connaît pas.
fn pascal_gap(node: Node, rope: &Rope) -> bool {
    let parent = node.parent().map_or("", |p| p.kind());
    let first = node.child(0).map_or("", |c| c.kind());
    let text = head(rope, node, 200);
    let lower = text.to_ascii_lowercase();
    // `raise;` seul, dans un bloc except : relance l'exception en cours.
    if first == "kRaise" && node.child_count() == 1 {
        return true;
    }
    // Propriété héritée republiée, sans type : `property Color;`, `property TabStop default True;`.
    if first == "kProperty" {
        let (_, rest) = word(&lower);
        let (_, rest) = word(rest.trim_start());
        let rest = rest.trim_start();
        let (next, _) = word(rest);
        return rest.starts_with(';') || matches!(next, "default" | "nodefault" | "stored" | "read" | "write" | "index" | "implements");
    }
    // Convention d'appel `safecall` (la grammaire attend « safecal »).
    let (w, rest) = word(&lower);
    if w == "safecall" && rest.trim_start().starts_with(';') {
        return true;
    }
    // Accesseur d'une propriété vers le champ d'un enregistrement : `read FPoint.X`.
    if parent == "declProp" && text.starts_with('.') && text[1..].starts_with(|c: char| c.is_alphabetic() || c == '_') {
        return true;
    }
    // Unité d'un programme avec son fichier : `uses Main in 'Main.pas' {FormMain};`.
    if parent == "declUses" && w == "in" && rest.trim_start().starts_with('\'') {
        return true;
    }
    // Type intervalle : `TNum = 1..4;`, `$00..$1F`, `-1..1`, `1..MaxInt`, `Lundi..Vendredi`.
    if parent.starts_with("declType") && subrange(text.trim_start_matches(|c: char| c == '=' || c.is_whitespace())) {
        return true;
    }
    // Et, l'intervalle mal lu, le nom de la déclaration suivante : `TBase =`.
    if text.trim_end().strip_suffix('=').is_some_and(|n| word(n).1.trim().is_empty())
        && let Some(prev) = node.prev_sibling().filter(|p| p.is_error())
        && subrange(head(rope, prev, 200).trim_start_matches(|c: char| c == '=' || c.is_whitespace()))
    {
        return true;
    }
    if text == "." && node.start_byte() > 0 && head_at(rope, node.start_byte() - 1) == Some('.') {
        return true;
    }
    false
}

/// Le caractère à l'octet `at`.
fn head_at(rope: &Rope, at: usize) -> Option<char> {
    (at < rope.len_bytes()).then(|| rope.char(rope.byte_to_char(at)))
}

/// `a..b` (suivi ou non de `;`), chaque borne une constante simple : nombre, `$hexa`, nom.
fn subrange(s: &str) -> bool {
    let s = s.trim_end().trim_end_matches(';').trim_end();
    let bound = |b: &str| {
        let b = b.trim().trim_start_matches(['-', '+']).trim_start_matches('$');
        // Une borne coupée à la fin du morceau lu : `1..`, la suite est un nom (`MaxInt`).
        b.is_empty() || b.chars().all(|c| c.is_alphanumeric() || c == '_')
    };
    s.split_once("..").is_some_and(|(a, b)| !a.trim().is_empty() && bound(a) && bound(b))
}

/// HTML : un `>` dans le texte, ou un `&` qui ne commence pas une entité (`Save & Export`),
/// sont permis par HTML5 ; la grammaire y voit une erreur.
fn html_gap(node: Node, rope: &Rope) -> bool {
    let text = head(rope, node, 2);
    let mut c = text.chars();
    match c.next() {
        Some('>') => true,
        Some('&') => !c.next().is_some_and(|n| n.is_ascii_alphanumeric() || n == '#'),
        _ => false,
    }
}

/// INI : une clé seule, sans `=` (`skip-name-resolve` des fichiers de MySQL), est permise par la
/// plupart des dialectes ; la grammaire la lit comme le début d'un réglage qui continue à la
/// ligne suivante.
fn ini_gap(node: Node) -> bool {
    // Clé seule en fin de fichier.
    if node.named_child_count() == 1 && node.named_child(0).is_some_and(|c| c.kind() == "setting_name") {
        return true;
    }
    // Clé seule suivie d'autres lignes : le réglage commence une ligne plus haut que l'erreur.
    node.parent().is_some_and(|p| {
        p.kind() == "setting" && p.child(0).is_some_and(|name| name.kind() == "setting_name" && name.end_position().row < node.start_position().row)
    })
}

/// Rust : `safe fn` dans un bloc `unsafe extern` (édition 2024).
fn rust_gap(node: Node, rope: &Rope) -> bool {
    node.parent().is_some_and(|p| p.kind() == "declaration_list")
        && head(rope, node, 8) == "safe"
        && node.next_sibling().is_some_and(|n| n.kind() == "function_signature_item")
}

#[cfg(test)]
mod deep_tests {
    #[test]
    fn a_deeply_nested_file_does_not_overflow_the_stack() {
        let text = format!("{}{}", "[{\"a\":\n".repeat(20_000), "1}]".repeat(20_000));
        let rope = crate::Rope::from_str(&text);
        let syntax = crate::syntax::Syntax::new(crate::Language::from_path(std::path::Path::new("x.json")), &rope).unwrap();
        let tree = syntax.tree().unwrap().clone();
        // Sur un fil à la pile courte, comme les fils de travail.
        std::thread::Builder::new().stack_size(256 << 10).spawn(move || {
            let _ = super::fold_end(&tree, 10);
            let _ = super::fold_end(&tree, 19_999);
        }).unwrap().join().unwrap();
    }
}

#[cfg(test)]
mod bash_tests {
    fn errors(text: &str) -> usize {
        let rope = crate::Rope::from_str(text);
        let syntax = crate::syntax::Syntax::new(crate::Language::from_path(std::path::Path::new("x.sh")), &rope).unwrap();
        super::syntax_errors(syntax.tree().unwrap(), crate::Language::Bash, &rope, 200).len()
    }

    /// Formes de `${…}` valides pour bash, que la grammaire ne connaît pas : pas d'erreur.
    #[test]
    fn bash_expansions_the_grammar_does_not_know() {
        assert_eq!(errors("printf '%s' \"${f:i++%10:1}\"\n"), 0);
        assert_eq!(errors("printf '%s\\n' \"${DETAIL:+  ($DETAIL)}\"\n"), 0);
        assert_eq!(errors("echo \"ok ${PREV:+ (retour : $0 --rollback $PREV)}\"\n"), 0);
        // Calcul dans le corps d'un document en ligne.
        assert_eq!(errors("cat <<EOF\nFini en $((s/60)) min $((s%60)) s (sans 'npm')\nEOF\necho ok\n"), 0);
        assert_eq!(errors("D=$(( $(date +%s) - T ))\ncat <<EOF\n\n${G}${B}  Fini en $((D/60))m$((D%60))s.${N}\n  (dans le conteneur 'node' : rien à installer)\nEOF\necho ok\n"), 0);
        // Les vraies erreurs restent.
        assert!(errors("if true; then\n  echo a\n") > 0);
        assert!(errors("echo \"pas fermé\n") > 0);
        assert!(errors("case x in\n") > 0);
    }
}

#[cfg(test)]
mod gap_tests {
    fn errors(file: &str, text: &str) -> Vec<String> {
        let rope = crate::Rope::from_str(text);
        let lang = crate::Language::from_path(std::path::Path::new(file));
        let syntax = crate::syntax::Syntax::new(lang, &rope).unwrap();
        super::syntax_errors(syntax.tree().unwrap(), lang, &rope, 200).into_iter().map(|(r, _)| text[r].to_string()).collect()
    }

    /// Delphi valide que tree-sitter-pascal ne connaît pas : pas d'erreur ; les vraies restent.
    #[test]
    fn pascal_forms_the_grammar_does_not_know() {
        let unit = "unit U;\ninterface\nuses Classes;\ntype\n  TJour = 1..7;\n  TOctet = $00..$FF;\n  TSigne = -1..1;\n  TBase = class(TPersistent)\n  private\n    FPos: TPoint;\n  public\n    function Valeur: Integer; safecall;\n    property X: Integer read FPos.X write FPos.X;\n  published\n    property Color;\n    property TabStop default True;\n  end;\nimplementation\nfunction Somme(A, B: Integer): Integer;\nasm\n  ADD EAX, EDX\n  JZ  @Fin\n  MOV EAX, [EDX+ECX*4]\n@Fin:\nend;\nprocedure P;\nbegin\n  try\n    Somme(1, 2);\n  except\n    raise;\n  end;\nend;\nend.\n";
        assert_eq!(errors("u.pas", unit), Vec::<String>::new());
        let program = "program Demo;\nuses\n  SysUtils,\n  Principale in 'Principale.pas' {FormPrincipale};\nbegin\nend.\n";
        assert_eq!(errors("demo.dpr", program), Vec::<String>::new());
        // Les vraies erreurs restent : bloc non fermé, propriété sans deux-points avant son type.
        assert!(!errors("v.pas", "unit V;\ninterface\nimplementation\nprocedure P;\nbegin\n  if True then\n    begin\nend;\nend.\n").is_empty());
        assert!(!errors("w.pas", "unit W;\ninterface\ntype\n  T = class\n  published\n    property Color Integer read F;\n  end;\nimplementation\nend.\n").is_empty());
    }

    /// HTML5 : `>` et `&` suivi d'un blanc sont du texte ; `<` suivi d'un blanc reste une erreur.
    #[test]
    fn html_text_with_bare_ampersand_or_greater_than() {
        assert_eq!(errors("a.html", "<p>Enregistrer & fermer</p>\n<p>Outils > Options</p>\n<p>a &amp; b</p>\n"), Vec::<String>::new());
        assert!(!errors("b.html", "<p>si < 1 mois</p>\n").is_empty());
        assert!(!errors("c.html", "<div><p>a</div>\n<span\n").is_empty());
    }

    /// INI : une clé seule (`skip-name-resolve` de MySQL) n'est pas une erreur.
    #[test]
    fn ini_key_without_value() {
        assert_eq!(errors("my.cnf", "[mysqld]\nport = 3306\nskip-name-resolve\n\n# commentaire\nmax_connections = 10\nskip-log-bin\n"), Vec::<String>::new());
        assert!(!errors("a.ini", "[section\nclé = 1\n").is_empty());
    }

    /// nginx : valeurs que la grammaire ne type pas (adresse et port, `valid=30s`).
    #[test]
    fn nginx_values_the_grammar_does_not_know() {
        let conf = "server {\n  location / {\n    fastcgi_pass 127.0.0.1:9000;\n  }\n  resolver 1.1.1.1 8.8.8.8 valid=30s;\n}\n";
        assert_eq!(errors("nginx/a.conf", conf), Vec::<String>::new());
        assert!(!errors("nginx/b.conf", "server {\n  listen 80;\n").is_empty());
    }

    /// Rust 2024 : `safe fn` dans un bloc `unsafe extern`.
    #[test]
    fn rust_safe_fn_in_unsafe_extern() {
        assert_eq!(errors("a.rs", "unsafe extern \"C\" {\n    safe fn getpid() -> i32;\n    fn free(p: *mut u8);\n}\n"), Vec::<String>::new());
        assert!(!errors("b.rs", "unsafe extern \"C\" {\n    sauf fn getpid() -> i32;\n}\n").is_empty());
    }

    /// CSS (grammaire corrigée, vendor/tree-sitter-css) : `url(…)` sans guillemets et chaînes
    /// qui contiennent une accolade.
    #[test]
    fn css_unquoted_url_and_braces_in_strings() {
        let css = "@font-face{font-family:\"F\";src:url(../webfonts/f.woff2) format(\"woff2\"),url(/f.ttf)}\na{background:url(./i.png) no-repeat;b:url( ../x.png )}\n.c{--fa:\"\\{\";}\n.d{content:\"}\";color:red}\n.e::before{content:'{'}\na[title=\"x{\"]:hover{color:red}\n";
        assert_eq!(errors("a.css", css), Vec::<String>::new());
        assert!(!errors("b.css", "a{color:red\n").is_empty());
        assert!(!errors("c.css", "a{background:url(../a.png}\nb{c:d}\n").is_empty());
    }
}
