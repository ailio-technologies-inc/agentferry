// The "Follows Claude Code logins" card: a stack of three notifications. Once a cycle (4 s, the card-loop cadence) a new
// one slides in at the top, the stack moves down as one piece and the oldest fades out under it, so no two cards ever
// cross. The finished picture is the stack as written; the notes that come round are in the <template>. Runs on the
// kit's ui.loop (on screen only, a pause button, still under reduced motion; held on a phone like the kit's fragments).
import { loop } from '../ui/ui.js';

document.querySelectorAll('[data-af-notes]').forEach((root) => {
  const list = root.querySelector('.ui-notify__list');
  const pool = [...root.querySelector('template').content.children];
  if (!list || !pool.length) return;
  const first = list.innerHTML;
  const keep = list.children.length;
  const times = [...list.children].map((li) => li.querySelector('time')?.textContent ?? '');
  let n = 0;
  const still = () => { n = 0; list.style.transition = list.style.transform = ''; if (list.innerHTML !== first) list.innerHTML = first; };
  if (matchMedia('(max-width: 639px)').matches) root.setAttribute('data-ui-still', '');
  loop(root, async (api) => {
    const step = list.firstElementChild.getBoundingClientRect().height + parseFloat(getComputedStyle(list).rowGap || '8');
    const li = pool[n++ % pool.length].cloneNode(true);
    li.classList.add('is-enter');
    list.prepend(li);
    const old = list.children[keep];
    list.style.transition = 'none';
    list.style.transform = `translateY(${-step}px)`;
    list.getBoundingClientRect();
    list.style.transition = 'transform 560ms cubic-bezier(.2,.7,.2,1)';
    list.style.transform = '';
    li.classList.remove('is-enter');
    if (old) old.classList.add('is-gone');
    [...list.children].forEach((k, i) => { const t = k.querySelector('time'); if (t && i < keep) t.textContent = times[i]; });
    await api.wait(600);
    while (list.children.length > keep) list.lastElementChild.remove();
    list.style.transition = '';
    await api.wait(3400);
  }, { still });
});
