<?php
declare(strict_types=1);

namespace App;

/** Les voisins sains des failles de SecTaint.php et SecRules.php : rien ne doit y être signalé. */
final class SecOk
{
    private const PAGES = ['home', 'contact'];

    public function cart(): mixed
    {
        return json_decode((string) ($_COOKIE['cart'] ?? ''), true);
    }

    public function page(): void
    {
        $p = (string) ($_GET['page'] ?? 'home');
        if (in_array($p, self::PAGES, true)) {
            include __DIR__ . '/pages/' . $p . '.php';
        }
    }

    public function back(): void
    {
        header('Location: /fiche.php?id=' . (int) $_GET['id']);
    }

    public function fetch(): string
    {
        $url = (string) $_POST['url'];
        if (!preg_match('~^https://api\.exemple\.fr/~', $url)) {
            return '';
        }
        $ch = curl_init($url);
        $out = curl_exec($ch);
        return is_string($out) ? $out : '';
    }

    public function contact(): bool
    {
        $email = filter_var($_POST['email'] ?? '', FILTER_VALIDATE_EMAIL);
        return $email !== false && mail('contact@exemple.fr', 'Contact', 'Bonjour', 'From: ' . $email);
    }

    public function key(): string
    {
        return (string) getenv('API_KEY');
    }

    /** @param array<string, string> $row */
    public function verify(array $row, string $given): bool
    {
        return hash_equals($row['token'], $given) && $row['token_type'] == 'bearer';
    }

    public function resetToken(): string
    {
        $token = bin2hex(random_bytes(16));
        $file = uniqid() . '.pdf';
        return $token . $file;
    }

    public function store(string $password): string
    {
        return password_hash($password, PASSWORD_DEFAULT) . md5('cache');
    }

    public function remember(string $value): void
    {
        setcookie('remember_token', $value, ['expires' => time() + 86400, 'httponly' => true, 'secure' => true, 'samesite' => 'Lax']);
        setcookie('theme', 'dark', time() + 86400);
    }

    public function upload(): void
    {
        $ext = strtolower(pathinfo((string) $_FILES['doc']['name'], PATHINFO_EXTENSION));
        if (in_array($ext, ['pdf', 'png'], true)) {
            move_uploaded_file($_FILES['doc']['tmp_name'], '/var/www/uploads/' . bin2hex(random_bytes(8)) . '.' . $ext);
        }
    }

    public function parse(string $xml): \DOMDocument
    {
        $d = new \DOMDocument();
        $d->loadXML($xml, LIBXML_NONET);
        return $d;
    }
}
