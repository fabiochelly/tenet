<?php
declare(strict_types=1);

namespace App;

final class Service
{
    public function __construct(private Repo $repo) {}

    public function a(int $id): string
    {
        return $this->repo->find($id)->name; // BUG:P02 null possible
    }

    public function b(): string
    {
        return $totl; // BUG:P03 variable indéfinie
    }

    public function c(User $u): string
    {
        return $u->nmae; // BUG:P04 propriété inexistante
    }

    public function d(User $u): string
    {
        return $u->labell(); // BUG:P05 méthode inexistante
    }

    public function e(User $u): string
    {
        return $u->secret(); // BUG:P06 méthode privée
    }

    public function f(User $u): void
    {
        $u->id = 4; // BUG:P07 readonly modifiée
    }

    public function g(): int
    {
        return $this->h('12'); // BUG:P08 string passée pour int (strict_types)
    }

    private function h(int $n): int
    {
        return $n * 2;
    }

    public function i(): int
    {
        return $this->h(1, 2); // BUG:P09 trop d'arguments
    }

    public function j(int $n): int // BUG:P10 pas de return sur un chemin
    {
        if ($n > 0) {
            return 1;
        }
    }

    public function k(bool $c): string
    {
        if ($c) {
            $msg = 'ok';
        }
        return $msg; // BUG:P11 variable peut-être indéfinie
    }

    public function l(string $hay): bool
    {
        if (strpos($hay, 'abc')) { // BUG:P12 position 0 vue comme faux
            return true;
        }
        return false;
    }

    public function m(int $x): int
    {
        if ($x = 3) { // BUG:P13 affectation dans la condition
            return 1;
        }
        return 0;
    }

    public function n(): string
    {
        return 'a' + 'b'; // BUG:P14 + sur des chaînes
    }

    public function o(): Base
    {
        return new Base(); // BUG:P15 classe abstraite instanciée
    }

    public function p(): string
    {
        return sprintf('%s %s', 'one'); // BUG:P16 sprintf : argument manquant
    }

    public function q(Status $s): string
    {
        return match ($s) { // BUG:P17 match non exhaustif (Pending)
            Status::Active => 'a',
            Status::Banned => 'b',
        };
    }

    public function r(): int
    {
        return UNKNOWN_CONST; // BUG:P18 constante inconnue
    }

    public function s(): void
    {
        try {
            $this->i();
        } catch (NotAnException $e) { // BUG:P19 classe d'exception inconnue
        }
    }

    public function t(array $list): array
    {
        foreach ($list as &$v) {
            $v = $v * 2;
        }
        foreach ($list as $v) { // BUG:P20 référence réutilisée : dernier élément écrasé
        }
        return $list;
    }

    public function u(int $id): string
    {
        $db = new \PDO('sqlite::memory:');
        return (string) $db->query('SELECT * FROM t WHERE id = ' . $_GET['id'])->fetchColumn(); // BUG:P21 injection SQL
    }

    public function v(): int
    {
        return 1;
        echo 'jamais'; // BUG:P22 inatteignable
    }

    public function w(User $u): int
    {
        return strlen($u->email()); // BUG:P23 ?string passé à strlen
    }

    public function x(array $a): int
    {
        $total = 0;
        for ($i = 0; $i <= count($a); $i++) { // BUG:P24 dépassement d'une case
            $total += $a[$i];
        }
        return $total;
    }

    public function y(int $kind): string
    {
        switch ($kind) {
            case 1:
                $r = 'one'; // BUG:P25 break manquant (fall-through)
            case 2:
                $r = 'two';
                break;
            default:
                $r = 'other';
        }
        return $r;
    }

    public function z(array $roles): bool
    {
        return in_array('0', $roles) === 1; // BUG:P26 in_array renvoie bool, jamais === 1
    }

    public function aa(string $s): int
    {
        return $s; // BUG:P27 type de retour faux
    }

    public function bb(): array
    {
        $cfg = ['host' => 'x', 'port' => 3306];
        return [$cfg['hots']]; // BUG:P28 clé inexistante
    }

    public function cc(): void
    {
        $unused = $this->i(); // BUG:P29 variable jamais lue
    }

    public function dd(?User $u): string
    {
        if ($u === null) {
            return $u->name; // BUG:P30 déréférencement de null certain
        }
        return '';
    }

    public function ee(): string
    {
        return htmlspecialchars(Status::Active); // BUG:P31 enum passée comme string
    }

    public function ff(): void
    {
        $this->repo->all(); // BUG:P32 méthode absente de la classe concrète
    }

    public function gg(int $a): int
    {
        return $a / 0; // BUG:P33 division par zéro
    }

    public function hh(array $items): ?int
    {
        $k = array_search('x', $items);
        if (!$k) { // BUG:P34 clé 0 traitée comme introuvable
            return null;
        }
        return (int) $k;
    }
}
