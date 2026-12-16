<?php

class ConvLedger {
    public static function post0(int $a): void {
        db::begin();
        db::query("INSERT INTO ledger (amount) VALUES ($a)");
        db::commit();
    }

    public static function post1(int $a): void {
        db::begin();
        db::query("INSERT INTO ledger (amount) VALUES ($a)");
        db::commit();
    }

    public static function post2(int $a): void {
        db::begin();
        db::query("INSERT INTO ledger (amount) VALUES ($a)");
        db::commit();
    }

    public static function post3(int $a): void {
        db::begin();
        db::query("INSERT INTO ledger (amount) VALUES ($a)");
        db::commit();
    }

    public static function post4(int $a): void {
        db::begin();
        db::query("INSERT INTO ledger (amount) VALUES ($a)");
        db::commit();
    }

    public static function post5(int $a): void {
        db::begin();
        db::query("INSERT INTO ledger (amount) VALUES ($a)");
        db::commit();
    }

    public static function post6(int $a): void {
        db::begin();
        db::query("INSERT INTO ledger (amount) VALUES ($a)");
        db::commit();
    }

    public static function post7(int $a): void {
        db::begin();
        db::query("INSERT INTO ledger (amount) VALUES ($a)");
        db::commit();
    }

    public static function post8(int $a): void {
        db::begin();
        db::query("INSERT INTO ledger (amount) VALUES ($a)");
        db::commit();
    }

    public static function post9(int $a): void {
        db::begin();
        db::query("INSERT INTO ledger (amount) VALUES ($a)");
        db::commit();
    }

    public static function transfer(int $a): void {
        db::begin(); // BUG:C04 transaction ouverte, jamais validée ni annulée
        db::query("INSERT INTO ledger (amount) VALUES ($a)");
        if ($a < 0) return;
        db::query("INSERT INTO ledger (amount) VALUES (-$a)");
    }
}
