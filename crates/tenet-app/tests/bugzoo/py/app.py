from dataclasses import dataclass
from typing import Optional


@dataclass
class User:
    id: int
    name: str
    email: Optional[str] = None


def find(uid: int) -> Optional[User]:
    return None


def y1() -> str:
    return find(1).name  # BUG:Y01 None possible


def y2() -> int:
    return totl  # BUG:Y02 nom inconnu


def y3(u: User) -> str:
    return u.nmae  # BUG:Y03 attribut inconnu


def y4() -> int:
    return len(find(1).email)  # BUG:Y04 None possible


def y5(n: int) -> int:  # BUG:Y05 return manquant (renvoie None)
    if n > 0:
        return 1


def y6(items=[]):  # BUG:Y06 défaut mutable
    items.append(1)
    return items


def y7(x: int) -> str:
    return x  # BUG:Y07 mauvais type de retour


def y8() -> int:
    return add(1)  # BUG:Y08 argument manquant


def add(a: int, b: int) -> int:
    return a + b


def y9(c: bool) -> str:
    if c:
        msg = "ok"
    return msg  # BUG:Y09 peut-être indéfini


def y10(d: dict) -> bool:
    try:
        return d["k"] == 1
    except:  # BUG:Y10 except nu
        return False


def y11(s: str) -> bool:
    return s is "abc"  # BUG:Y11 is avec un littéral


def y12(xs: list[int]) -> int:
    total = 0
    for i in range(len(xs) + 1):  # BUG:Y12 dépassement
        total += xs[i]
    return total
