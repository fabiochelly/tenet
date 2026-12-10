//! Les noms des commandes de la grille et de leurs groupes, tels que l'interface les montre.
//! Une commande garde son nom anglais comme identifiant (les menus et les raccourcis la
//! retrouvent par lui) ; l'écran montre son libellé, écrit en français et traduit par `t`.

/// (identifiant, libellé en français).
pub const NAMES: &[(&str, &str)] = &[
    ("Anonymise…", "Anonymiser…"),
    ("Clean up…", "Nettoyer…"),
    ("Combine files…", "Combiner des fichiers…"),
    ("Compare with another tab or file…", "Comparer avec un autre onglet ou fichier…"),
    ("Convert formats…", "Convertir les formats…"),
    ("Delete from the start row to here", "Supprimer de la ligne de départ jusqu'ici"),
    ("Delete hidden rows", "Supprimer les lignes masquées"),
    ("Delete the selected rows", "Supprimer les lignes sélectionnées"),
    ("Discard all edits and reload from disk", "Abandonner les modifications et relire le fichier"),
    ("Duplicate groups: in file order", "Groupes de doublons : dans l'ordre du fichier"),
    ("Duplicate groups: least sure first", "Groupes de doublons : les moins sûrs d'abord"),
    ("Edit filtered rows…", "Modifier les lignes filtrées…"),
    ("Export as a Markdown table", "Exporter en tableau Markdown"),
    ("Export as an HTML table", "Exporter en tableau HTML"),
    ("Export as JSON", "Exporter en JSON"),
    ("Export as JSON Lines", "Exporter en JSON Lines"),
    ("Export as TSV", "Exporter en TSV"),
    ("Extract the rows shown to a new file", "Extraire les lignes affichées dans un nouveau fichier"),
    ("Fill by example", "Remplir d'après un exemple"),
    ("Fill empty cells from above", "Remplir les cellules vides avec celle du dessus"),
    ("Fill series down", "Prolonger la série vers le bas"),
    ("Find & replace", "Rechercher et remplacer"),
    ("Follow the end of the file (tail -f)", "Suivre la fin du fichier (tail -f)"),
    ("Freeze the first column", "Figer la première colonne"),
    ("Insert a function (ƒx)", "Insérer une fonction (ƒx)"),
    ("Look up from another tab…", "Chercher dans un autre onglet…"),
    ("Mark duplicates…", "Marquer les doublons…"),
    ("Mark the start row", "Marquer la ligne de départ"),
    ("Merge columns…", "Fusionner des colonnes…"),
    ("Remove duplicates…", "Supprimer les doublons…"),
    ("Remove noise words…", "Retirer des mots parasites…"),
    ("Remove the duplicate marks", "Retirer les marques de doublons"),
    ("Review changes…", "Revoir les modifications…"),
    ("Save as compressed z64 file", "Enregistrer en fichier compressé z64"),
    ("Save as Excel workbook", "Enregistrer en classeur Excel"),
    ("Save as Parquet file", "Enregistrer en fichier Parquet"),
    ("Save as SQLite database", "Enregistrer en base SQLite"),
    ("Select block", "Sélectionner le bloc"),
    ("Select from the start row to here", "Sélectionner de la ligne de départ jusqu'ici"),
    ("Show all rows again (leave the duplicates view)", "Réafficher toutes les lignes (quitter la vue des doublons)"),
    ("Show only the duplicate rows", "N'afficher que les lignes en double"),
    ("Show or hide columns…", "Afficher ou masquer des colonnes…"),
    ("Show the start row", "Aller à la ligne de départ"),
    ("Split column…", "Scinder la colonne…"),
    ("Split into files…", "Découper en fichiers…"),
    ("Stop following the file", "Ne plus suivre le fichier"),
    ("Unfreeze the columns", "Libérer les colonnes"),
    ("Write the sorted order to the file", "Écrire l'ordre trié dans le fichier"),
    ("Why does this row look wrong?", "Pourquoi cette ligne semble-t-elle fausse ?"),
    ("Clear all filters", "Effacer tous les filtres"),
    ("Fit every column to its content", "Ajuster chaque colonne à son contenu"),
    ("Reset the column widths", "Rétablir la largeur des colonnes"),
    ("Computed column…", "Colonne calculée…"),
    // Les groupes.
    ("Columns", "Colonnes"),
    ("Edit", "Édition"),
    ("Rows", "Lignes"),
    ("Save", "Enregistrer"),
    ("Transform the file", "Transformer le fichier"),
    ("View", "Affichage"),
];

/// Le libellé d'une commande ou d'un groupe, dans la langue choisie (l'identifiant lui-même
/// s'il n'a pas de libellé).
pub fn label(id: &'static str) -> &'static str {
    NAMES.iter().find(|n| n.0 == id).map_or(id, |n| crate::i18n::t(n.1))
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_command_has_a_label() {
        for c in super::super::commands() {
            assert!(super::NAMES.iter().any(|n| n.0 == c.name), "sans libellé : {}", c.name);
            assert!(super::NAMES.iter().any(|n| n.0 == c.group), "sans libellé : {}", c.group);
        }
    }
}
