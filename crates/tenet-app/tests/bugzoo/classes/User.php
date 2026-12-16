<?php
declare(strict_types=1);

namespace App;

final class User
{
    public function __construct(
        public readonly int $id,
        public string $name,
        private ?string $email = null,
    ) {}

    public function email(): ?string
    {
        return $this->email;
    }

    private function secret(): string
    {
        return 'x';
    }

    public function label(): string
    {
        return $this->name;
    }
}
