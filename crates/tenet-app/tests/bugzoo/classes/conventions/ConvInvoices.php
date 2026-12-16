<?php
// Conventions apprises (chantier « Bugs as Deviant Behavior ») : le projet fait une chose
// presque partout ; les repères marqués sont les exceptions.

class ConvInvoices {
    protected function authorized(): bool {
        return users::have_rights(4);
    }

    private function find(int $id): array|false {
        return db::row("SELECT * FROM invoices WHERE id=$id");
    }

    #[ajax]
    public function action0(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=0 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action1(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=1 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action2(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=2 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action3(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=3 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action4(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=4 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action5(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=5 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action6(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=6 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action7(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=7 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action8(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=8 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action9(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=9 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action10(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=10 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action11(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=11 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action12(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=12 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action13(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=13 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action14(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=14 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action15(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=15 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action16(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=16 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action17(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=17 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action18(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=18 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function action19(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        $id = (int)$args['id'];
        $inv = $this->find($id);
        if (!$inv) return ['status' => 0];
        db::query("UPDATE invoices SET step=19 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']];
    }

    #[ajax]
    public function export(array $args): array { // BUG:C01 point d'entrée sans contrôle de droits
        $id = (int)$args['id'];
        $inv = $this->find($id);
        db::query("UPDATE invoices SET exported=1 WHERE id=$id");
        return ['status' => 1, 'total' => $inv['total']]; // BUG:C02 résultat de find() non vérifié
    }

    #[ajax]
    public function rename(array $args): array {
        if (!$this->authorized()) return ['status' => 0];
        db::query("UPDATE invoices SET name='x' WHERE id=" . $args['id']); // BUG:C03 donnée brute dans le SQL
        return ['status' => 1];
    }
}
