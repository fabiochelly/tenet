const params = new URLSearchParams(location.search);
const q = params.get('q');

export function showSearch(box) {
  box.innerHTML = '<b>' + q + '</b>'; // BUG:S16 HTML venu de l'adresse
}

export function showHash(box) {
  box.insertAdjacentHTML('beforeend', location.hash.slice(1)); // BUG:S17 HTML venu de l'ancre
}

export function listen(run) {
  window.addEventListener('message', (e) => { // BUG:S18 message sans contrôle d'origine
    run(e.data.cmd);
  });
}

export function later(code) {
  setTimeout('run(' + code + ')', 10); // BUG:S19 setTimeout d'une chaîne
}
