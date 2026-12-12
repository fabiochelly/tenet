//! Traductions d'Emmet et de la palette « aller à n'importe quoi » (`fichier@symbole`,
//! `fichier:ligne`, `#mot`) : français, anglais, espagnol.

pub const TABLE: &[(&str, &str, &str)] = &[
    ("Développer l'abréviation Emmet", "Expand Emmet abbreviation", "Expandir la abreviatura Emmet"),
    ("Emmet (Tab déploie les abréviations)", "Emmet (Tab expands abbreviations)", "Emmet (Tab expande las abreviaturas)"),
    ("Emmet activé", "Emmet enabled", "Emmet activado"),
    ("Emmet désactivé", "Emmet disabled", "Emmet desactivado"),
    ("Ligne {}, colonne {}", "Line {}, column {}", "Línea {}, columna {}"),
    ("Mot à chercher dans le fichier…", "Word to find in the file…", "Palabra que buscar en el archivo…"),
    ("@ symbole · # mot · : ligne · fichier@symbole · fichier:ligne · > commandes", "@ symbol · # word · : line · file@symbol · file:line · > commands", "@ símbolo · # palabra · : línea · archivo@símbolo · archivo:línea · > comandos"),
];
