<?php
declare(strict_types=1);

namespace App;

use DateTime;

/** Pièges des fonctions de PHP : la connaissance des API livrée avec tenet (apiknow). */
final class LibApi
{
    public function parseDate(string $s): string
    {
        return DateTime::createFromFormat('d/m/Y', $s)->format('Y-m-d'); // BUG:L01 createFromFormat peut renvoyer false
    }

    public function width(string $path): int
    {
        $size = getimagesize($path);

        return (int) $size[0]; // BUG:L02 getimagesize peut renvoyer false
    }

    /** @param list<int> $ids */
    public function sorted(array $ids): mixed
    {
        $out = sort($ids); // BUG:L03 sort renvoie true, pas le tableau

        return $out;
    }

    public function stamp(): string
    {
        return date('d/m/Y H:m'); // BUG:L04 m est le mois, pas les minutes
    }

    public function code(string $ref): string
    {
        preg_match('/^([A-Z]+)-(\d+)$/', $ref, $m);

        return $m[2]; // BUG:L05 sans correspondance $m est vide
    }

    /** @return array{DateTime, DateTime} */
    public function week(): array
    {
        $start = new DateTime('monday this week');
        $end = $start->modify('+6 days'); // BUG:L06 $start est décalé lui aussi

        return [$start, $end];
    }

    public function fromRow(\mysqli_result $r): string
    {
        $row = mysqli_fetch_assoc($r);

        return (string) $row['name']; // BUG:L07 plus aucune ligne : null
    }

    public function day(DateTime $d): string
    {
        return $d->format('Y-m-D'); // BUG:L08 D est le nom du jour
    }
}
