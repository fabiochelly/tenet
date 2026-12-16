// @ts-check
'use strict';

/**
 * @param {number} a
 * @param {number} b
 * @returns {number}
 */
function add(a, b) {
  return a + b;
}

async function load() {
  return { ok: true };
}

export function j1() {
  return totl; // BUG:J01 variable indéfinie
}

export function j2() {
  return add(1); // BUG:J02 argument manquant
}

export function j3() {
  return add('1', 2); // BUG:J03 chaîne pour un nombre
}

export function j4() {
  const list = [1, 2, 3];
  return list.lenght; // BUG:J04 propriété mal écrite
}

export function j5() {
  const x = 1;
  x = 2; // BUG:J05 const réaffectée
  return x;
}

export async function j6() {
  if (load()) { // BUG:J06 promesse toujours vraie (await oublié)
    return 1;
  }
  return 0;
}

export function j7(v) {
  return v === NaN; // BUG:J07 comparaison à NaN
}

export function j8(v) {
  return typeof v === 'undefiend'; // BUG:J08 typeof mal écrit
}

export function j9() {
  return [10, 9, 1].sort(); // BUG:J09 tri lexicographique de nombres
}

export function j10() {
  return 1;
  console.log('jamais'); // BUG:J10 inatteignable
}

export function j11() {
  return { a: 1, a: 2 }; // BUG:J11 clé en double
}

export function j12(x) {
  if (x = 3) { // BUG:J12 affectation dans la condition
    return 1;
  }
  return 0;
}

export function j13() {
  const r = [1, 2].map((v) => { v * 2; }); // BUG:J13 map sans return
  return r;
}

export function j14() {
  return y + 1; // BUG:J14 utilisation avant déclaration (TDZ)
  let y = 1;
}

export async function j15(ids) {
  ids.forEach(async (id) => { await load(id); }); // BUG:J15 async dans forEach : rien n'est attendu
  return 'done';
}

export function j16(obj) {
  return obj.user.name.toUpperCase(); // BUG:J16 aucune vérification (non décelable sans types)
}

export function j17() {
  const el = document.getElementById('x');
  return el.value; // BUG:J17 el peut être null, et HTMLElement n'a pas value
}

export function j18(s) {
  return s.replace('a', 'b').replaceAll(/a/, 'c'); // BUG:J18 replaceAll avec regex sans g
}

export function j19() {
  return undefinedFn(); // BUG:J19 fonction inconnue
}

export function j20(list) {
  for (let i = 0; i <= list.length; i++) { // BUG:J20 dépassement
    console.log(list[i].id);
  }
}
