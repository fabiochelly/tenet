<?php
declare(strict_types=1);

namespace App;

final class Ok
{
    public function __construct(private Repo $repo) {}

    public function name(int $id): string
    {
        $u = $this->repo->find($id);
        if ($u === null) {
            return '';
        }
        $e = $u->email();
        $len = $e !== null ? strlen($e) : 0;
        $items = [1, 2, 3];
        $sum = 0;
        foreach ($items as $i => $v) {
            $sum += $v * $i;
        }
        return $u->label() . ':' . $len . ':' . $sum . ':' . sprintf('%s-%d', 'a', 3);
    }

    public function status(Status $s): string
    {
        return match ($s) {
            Status::Active => 'a',
            Status::Banned, Status::Pending => 'b',
        };
    }
}
