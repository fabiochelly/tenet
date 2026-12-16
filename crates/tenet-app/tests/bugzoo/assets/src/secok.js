const params = new URLSearchParams(location.search);
const q = params.get('q');

export function showSearch(box) {
  box.textContent = q;
}

export function showPage(box, html) {
  box.innerHTML = html;
}

export function listen(run) {
  window.addEventListener('message', (e) => {
    if (e.origin !== 'https://crm.exemple.fr') return;
    run(e.data.cmd);
  });
}

export function later(run) {
  setTimeout(() => run(), 10);
}
