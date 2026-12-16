<?php
declare(strict_types=1);

namespace App;

final class SecTaint
{
    public function cart(): mixed
    {
        return unserialize((string) ($_COOKIE['cart'] ?? '')); // BUG:S01 désérialisation d'un cookie
    }

    public function page(): void
    {
        include __DIR__ . '/pages/' . $_GET['page'] . '.php'; // BUG:S02 inclusion d'un chemin de la requête
    }

    public function back(): void
    {
        header('Location: ' . $_GET['next']); // BUG:S03 redirection ouverte
    }

    public function fetch(): string
    {
        $url = (string) $_POST['url'];
        $ch = curl_init($url); // BUG:S04 SSRF par curl
        $out = curl_exec($ch);
        return is_string($out) ? $out : '';
    }

    public function preview(): string
    {
        return (string) file_get_contents('https://' . $_GET['host'] . '/feed'); // BUG:S05 SSRF par file_get_contents
    }

    public function contact(): bool
    {
        return mail('contact@exemple.fr', 'Contact', 'Bonjour', 'From: ' . $_POST['email']); // BUG:S06 en-têtes de mail injectables
    }

    public function calc(): mixed
    {
        return eval('return ' . $_GET['expr'] . ';'); // BUG:S07 eval de la requête
    }

    public function import(): string
    {
        extract($_POST); // BUG:S08 extract de la requête
        return 'ok';
    }
}
