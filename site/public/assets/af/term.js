// agentferry's simulated terminals. A group ([data-af-run]) holds one or more terminals ([data-af-term]); its lines, as
// written in the HTML, are the finished picture (shown without script, under reduced motion and between cycles). A
// cycle replays them: each command ([data-cmd], its typed text in .c) is typed a character at a time at a human pace at
// the terminal's prompt, then its output lines appear one by one; older lines scroll off the top the way a full terminal
// scrolls. The cycle ends on the finished picture with the cursor blinking at a fresh prompt, holds, and runs again.
//   data-o="2"        on a line: the step it starts, across the group's terminals (lines after it follow in order)
//   data-wait="900"   on a line: wait this long before it (a command's run time, a sign-in in the browser)
//   data-paste        on a span inside .c: that text arrives at once, as a paste
//   data-af-phone-still on the group: held on its finished picture on a phone
// It runs on the kit's ui.loop: it starts when on screen, stops off screen, has a pause button and rests under reduced
// motion. The last line of each terminal is its fresh prompt ([data-prompt]).
import { loop } from '../ui/ui.js';

const rnd = (a, b) => a + Math.random() * (b - a);

function setup(term) {
  const body = term.querySelector('.af-term__body');
  const track = term.querySelector('.af-term__track');
  const lines = [...track.children];
  const original = lines.map((l) => l.cloneNode(true));
  // data-af-under="<selector>": a piece of the group that lies over this terminal's lower part (the hero's follower);
  // the lines stop above it
  const cover = term.dataset.afUnder ? term.closest('[data-af-run]').querySelector(term.dataset.afUnder) : null;
  const fit = () => {
    // a full terminal shows its newest lines: drop whole lines off the top until the rest fits
    const cs = getComputedStyle(body);
    let room = body.clientHeight - parseFloat(cs.paddingTop) - parseFloat(cs.paddingBottom);
    if (cover && cover.offsetParent) {
      const k = body.getBoundingClientRect().height / (body.offsetHeight || 1) || 1;   // a scaled box measures in its own px
      const top = (cover.getBoundingClientRect().top - body.getBoundingClientRect().top) / k - parseFloat(cs.paddingTop) - 12;
      if (top > 0) room = Math.min(room, top);
    }
    while (track.children.length > 1 && track.scrollHeight > room + 1) track.firstElementChild.remove();
  };
  const finished = () => {
    track.replaceChildren(...original.map((l) => l.cloneNode(true)));
    fit();
  };
  return { term, body, track, original, fit, finished };
}

function steps(group, terms) {
  const all = [];
  terms.forEach((t, ti) => {
    let o = 0, k = 0;
    t.original.forEach((ln, i) => {
      if (ln.hasAttribute('data-prompt')) return;
      if (ln.dataset.o) { o = parseFloat(ln.dataset.o); k = 0; }
      all.push({ t, ln, o, k: k++, ti, i });
    });
  });
  return all.sort((a, b) => a.o - b.o || a.ti - b.ti || a.k - b.k);
}

function run(group) {
  const terms = [...group.querySelectorAll('[data-af-term]')].map(setup);
  if (!terms.length) return;
  const plan = steps(group, terms);
  // below the hero, a phone shows the finished terminal (as the kit holds its card loops on a phone); it still plays on focus
  if (group.hasAttribute('data-af-phone-still') && matchMedia('(max-width: 639px)').matches) group.setAttribute('data-ui-still', '');
  const still = () => terms.forEach((t) => t.finished());
  still();
  // once the hero's entrance has settled, measure again
  setTimeout(() => { if (!group.classList.contains('is-af-typing')) still(); }, 900);
  if (typeof ResizeObserver === 'function') {
    let w = 0;
    new ResizeObserver(() => { const nw = group.clientWidth; if (nw !== w) { w = nw; if (!group.classList.contains('is-af-typing')) still(); } }).observe(group);
  }
  const cursor = () => { const c = document.createElement('span'); c.className = 'af-term__cur'; return c; };
  // the line each terminal writes next: the fresh prompt, where the cursor waits
  const pending = new Map();
  loop(group, async (api) => {
    group.classList.add('is-af-typing');
    try {
      for (const t of terms) {
        const last = t.track.lastElementChild;
        pending.set(t, last);
      }
      for (const s of plan) {
        const { t, ln } = s;
        const wait = parseFloat(ln.dataset.wait || '0');
        if (wait) await api.wait(wait);
        let at = pending.get(t);
        if (ln.hasAttribute('data-cmd')) {
          // the command line takes the fresh prompt's place: its prompt shows, then the command is typed
          const line = ln.cloneNode(true);
          const c = line.querySelector('.c');
          const parts = [...c.childNodes].map((n) => ({ paste: n.nodeType === 1 && n.hasAttribute('data-paste'), node: n }));
          c.replaceChildren();
          const cur = cursor();
          line.append(cur);
          if (!at || !at.isConnected) { at = document.createElement('span'); t.track.append(at); }
          at.replaceWith(line);
          t.fit();
          await api.wait(rnd(380, 620));
          for (const p of parts) {
            if (p.paste) { c.append(p.node.cloneNode(true)); t.fit(); await api.wait(rnd(260, 360)); continue; }
            const text = p.node.textContent;
            const holder = p.node.nodeType === 1 ? p.node.cloneNode(false) : document.createTextNode('');
            c.append(holder);
            for (const ch of text) {
              if (holder.nodeType === 3) holder.data += ch; else holder.textContent += ch;
              t.fit();
              await api.wait(ch === ' ' ? rnd(110, 190) : rnd(65, 135));
            }
          }
          await api.wait(rnd(320, 480));       // a look before Enter
          cur.remove();
          const next = document.createElement('span');
          next.className = 'af-term__ln';
          next.append(cursor());
          line.after(next);
          pending.set(t, next);
          t.fit();
          await api.wait(160);
        } else {
          // output: a line at a time, written above the cursor
          const line = ln.cloneNode(true);
          if (!at || !at.isConnected) { at = document.createElement('span'); at.className = 'af-term__ln'; t.track.append(at); pending.set(t, at); }
          at.before(line);
          t.fit();
          await api.wait(rnd(70, 140));
        }
      }
      // each terminal ends on its fresh prompt, the finished picture; hold it
      for (const t of terms) {
        const at = pending.get(t);
        const prompt = t.original[t.original.length - 1].cloneNode(true);
        if (at && at.isConnected) at.replaceWith(prompt); else t.track.append(prompt);
        t.fit();
      }
      await api.wait(5200);
    } finally {
      group.classList.remove('is-af-typing');
    }
  }, { still, rest: Number(group.dataset.afRest || 900) });
}

document.querySelectorAll('[data-af-run]').forEach(run);
