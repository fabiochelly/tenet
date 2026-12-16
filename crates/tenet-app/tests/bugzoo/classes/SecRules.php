<?php
declare(strict_types=1);

namespace App;

final class SecRules
{
    private const API_KEY = 'k3J9xQ2mP8vL4rT7wZ1n'; // BUG:S09 clé d'API écrite en dur

    public function key(): string
    {
        return self::API_KEY;
    }

    /** @param array<string, string> $row */
    public function verify(array $row, string $given): bool
    {
        return $row['token'] == $given; // BUG:S10 comparaison laxiste d'un jeton
    }

    public function resetToken(): string
    {
        $token = md5((string) mt_rand()); // BUG:S11 hasard prévisible pour un jeton
        return $token;
    }

    public function store(string $password): string
    {
        return sha1($password); // BUG:S12 mot de passe haché en sha1
    }

    public function remember(string $value): void
    {
        setcookie('remember_token', $value, time() + 86400); // BUG:S13 cookie sans httponly
    }

    public function upload(): void
    {
        move_uploaded_file($_FILES['doc']['tmp_name'], '/var/www/uploads/' . $_FILES['doc']['name']); // BUG:S14 envoi sans contrôle d'extension
    }

    public function parse(string $xml): \DOMDocument
    {
        $d = new \DOMDocument();
        $d->loadXML($xml, LIBXML_NOENT); // BUG:S15 entités externes
        return $d;
    }
}
