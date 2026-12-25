// Writes steps into the program and nothing else. The maze is in the text, and the font draws it.
const FORWARD = 1;
const BACK = 2;
const RIGHT = 3;
const LEFT = 4;
const KEYS = {
  ArrowUp: FORWARD, ArrowDown: BACK, ArrowRight: RIGHT, ArrowLeft: LEFT,
  w: FORWARD, s: BACK, d: RIGHT, a: LEFT,
};
/** A longer line has more fuel, and the longest line that the font knows has room for this many. */
const MOST_STEPS = 250;
const MOST_MOVES = 100;
const SHORTEST_LINE = 8400;
const LINE_PER_STEP = 22;
const LINE_PER_MOVE = 20;
const LONGEST_MOVE = 99;

const view = document.querySelector('.board');
const status = document.querySelector('#status');
const program = view.textContent.trimEnd();

let moves = [];
let isDrawing = false;

function countSteps() {
  return moves.reduce((steps, move) => steps + move.steps, 0);
}

function draw() {
  /** A move is its kind and then two digits of steps. */
  const written = moves.map((move) => move.kind * 100 + move.steps).join(', ');
  const code = program.replace(/moves = \[[^\]]*\]/, `moves = [${written}]`);

  view.textContent = code.padEnd(SHORTEST_LINE + countSteps() * LINE_PER_STEP + moves.length * LINE_PER_MOVE);
}

/** Held keys repeat faster than some computers can draw, and only the last picture matters. */
function drawSoon() {
  if (isDrawing) return;

  isDrawing = true;
  requestAnimationFrame(() => {
    isDrawing = false;
    draw();
  });
}

function move(kind) {
  const last = moves.at(-1);

  if (countSteps() >= MOST_STEPS || moves.length >= MOST_MOVES) {
    status.textContent = 'You are too tired to walk on. Backspace takes a step back in time.';
    return;
  }

  if (last?.kind === kind && last.steps < LONGEST_MOVE) {
    last.steps += 1;
  } else {
    moves.push({ kind, steps: 1 });
  }

  drawSoon();
}

function undo() {
  const last = moves.at(-1);

  if (countSteps() <= 1) return;

  if (last.steps > 1) {
    last.steps -= 1;
  } else {
    moves.pop();
  }

  drawSoon();
}

function reset() {
  moves = [{ kind: FORWARD, steps: 1 }];
  status.textContent = 'Find the door made of diamonds. The up arrow walks, left and right turn, and Backspace takes a step back in time.';
  draw();
}

document.addEventListener('keydown', (event) => {
  if (event.metaKey || event.ctrlKey || event.altKey) return;

  const kind = KEYS[event.key];

  if (kind && event.target.type !== 'radio') {
    event.preventDefault();
    move(kind);
  }

  if (event.key === 'Backspace') {
    event.preventDefault();
    undo();
  }
});

for (const button of document.querySelectorAll('[data-kind]')) {
  button.addEventListener('click', () => move(Number(button.dataset.kind)));
}

document.querySelector('#undo').addEventListener('click', undo);
document.querySelector('#again').addEventListener('click', reset);

reset();
