<?php
declare(strict_types=1);

namespace App;

use DateTime;
use DateTimeImmutable;

/** Les mêmes fonctions, employées correctement : rien ne doit être signalé. */
final class LibOk
{
    public function parseDate(string $s): string
    {
        $d = DateTime::createFromFormat('d/m/Y', $s);

        return $d === false ? '' : $d->format('Y-m-d');
    }

    public function width(string $path): int
    {
        $size = getimagesize($path);
        if ($size === false) {
            return 0;
        }

        return $size[0];
    }

    /**
     * @param list<int> $ids
     * @return list<int>
     */
    public function sorted(array $ids): array
    {
        sort($ids);

        return $ids;
    }

    public function stamp(): string
    {
        return date('d/m/Y H:i') . ' ' . date('Y-m-d\TH:i:sP') . ' ' . date('D, d M Y');
    }

    public function code(string $ref): string
    {
        if (!preg_match('/^([A-Z]+)-(\d+)$/', $ref, $m)) {
            return '';
        }

        return $m[2];
    }

    /** @return array{DateTimeImmutable, DateTimeImmutable} */
    public function week(): array
    {
        $start = new DateTimeImmutable('monday this week');
        $end = $start->modify('+6 days');

        return [$start, $end];
    }

    public function fromRow(\mysqli_result $r): string
    {
        $names = [];
        while ($row = mysqli_fetch_assoc($r)) {
            $names[] = (string) $row['name'];
        }

        return implode(', ', $names);
    }

    /** @return array<string, mixed> */
    public function decode(string $json): array
    {
        $data = json_decode($json, true, 512, JSON_THROW_ON_ERROR);

        return is_array($data) ? $data : [];
    }
}
