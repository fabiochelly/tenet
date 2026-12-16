// @ts-check
'use strict';

/** @param {number[]} xs */
export function total(xs) {
  let s = 0;
  for (const x of xs) {
    s += x;
  }
  return [...xs].sort((a, b) => a - b).length + s;
}
