// The demo issues a pickup and a reply per session. Play the same sequence as
// everett-rs/src/ask/demo.rs, using the answers already on the page.
(() => {
  const demo = document.querySelector('.ask-demo');
  if (!demo) return;
  const rows = [...demo.querySelectorAll('dt')];
  const controls = demo.querySelector('.ask-playback');
  const button = controls.querySelector('button');
  const position = controls.querySelector('input');
  const counter = controls.querySelector('output');
  const events = ['codex/tests', 'claude/api', 'codex/tests', 'pi/rollout', 'pi/rollout', 'claude/api'];
  const stages = ['Queued', 'Picked up', 'Replied'];
  const end = events.length;
  let timer;
  let playing = false;
  position.max = end;

  function show(step, play = false) {
    clearTimeout(timer);
    playing = play && step < end;
    const seen = events.slice(0, step);
    let replies = 0;
    for (const row of rows) {
      const id = row.querySelector('span').textContent;
      const count = seen.filter(name => name === id).length;
      row.querySelector('small').textContent = stages[count];
      row.parentElement.dataset.stage = stages[count];
      if (count === 2) replies++;
    }
    const label = `${replies} of ${rows.length} replies`;
    if (counter.textContent !== label) counter.textContent = label;
    position.value = step;
    position.setAttribute('aria-valuetext', `Step ${step + 1} of ${end + 1}, ${label}`);
    button.textContent = playing ? 'Pause' : step === end ? 'Replay' : 'Play';
    if (playing) timer = setTimeout(() => show(step + 1, true), 700);
  }

  position.addEventListener('input', () => show(position.valueAsNumber));
  button.addEventListener('click', () => {
    const step = position.valueAsNumber;
    show(step === end ? 0 : step, !playing);
  });
  show(end);
  controls.hidden = false;
})();
