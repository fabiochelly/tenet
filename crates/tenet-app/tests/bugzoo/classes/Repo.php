<?php
declare(strict_types=1);

namespace App;

interface Store
{
    public function find(int $id): ?User;
    public function all(): array;
}

enum Status: string
{
    case Active = 'active';
    case Banned = 'banned';
    case Pending = 'pending';
}

abstract class Base
{
    abstract public function run(): void;
}

final class Repo implements Store // BUG:P01 all() non implémentée
{
    /** @var array<int, User> */
    private array $users = [];

    public function find(int $id): ?User
    {
        return $this->users[$id] ?? null;
    }
}
