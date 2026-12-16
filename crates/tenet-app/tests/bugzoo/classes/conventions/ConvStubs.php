<?php
// Ce que le projet fournit aux conventions (base de données, droits, attribut des points d'entrée).

#[Attribute(Attribute::TARGET_METHOD)]
class ajax {}

class users {
    public static function have_rights(int $right): bool {
        return $right > 0 && isset($_SESSION['rights'][$right]);
    }
}

class db {
    public static function row(string $sql): array|false {
        return $sql === '' ? false : [];
    }

    public static function query(string $sql): bool {
        return $sql !== '';
    }

    public static function begin(): void {}

    public static function commit(): void {}
}
