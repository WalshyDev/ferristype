// Writes turns into the program and nothing else. The game is in the text, and the font plays it.
const UP = 1;
const RIGHT = 2;
const DOWN = 3;
const LEFT = 4;
const KEYS = {
  ArrowUp: UP, ArrowRight: RIGHT, ArrowDown: DOWN, ArrowLeft: LEFT,
  w: UP, d: RIGHT, s: DOWN, a: LEFT,
};
const STEP_MS = 210;
/** The program counts down from this. More would not fit in the longest line that the font knows. */
const MOST_STEPS = 600;
/** A longer line has more fuel, and each step and each turn needs some. */
const SHORTEST_LINE = 1000;
const LINE_PER_STEP = 11;
const LINE_PER_TURN = 52;
/** As many as an array has room for. */
const MOST_TURNS = 128;
const LONGEST_TURN = 99;
const SWIPE_PX = 24;

const board = document.querySelector('.board');
const status = document.querySelector('#status');
const program = board.textContent.trimEnd();

let turns = [];
let wanted = [];
let timer = null;

/** A turn is its direction and then two digits of steps. */
function writeTurns() {
  return turns.map((turn) => turn.way * 100 + turn.steps).join(', ');
}

function countSteps() {
  return turns.reduce((steps, turn) => steps + turn.steps, 0);
}

function draw() {
  const code = program.replace(/turns = \[[^\]]*\]/, `turns = [${writeTurns()}]`);
  board.textContent = code.padEnd(SHORTEST_LINE + countSteps() * LINE_PER_STEP + turns.length * LINE_PER_TURN);
}

function step() {
  const last = turns.at(-1);
  const way = wanted.shift() ?? last.way;

  if (way === last.way && last.steps < LONGEST_TURN) {
    last.steps += 1;
  } else {
    turns.push({ way, steps: 1 });
  }

  draw();

  if (countSteps() >= MOST_STEPS || turns.length >= MOST_TURNS) {
    stop('That was the last step. Enter starts again.');
  }
}

function stop(message) {
  clearInterval(timer);
  timer = null;
  status.textContent = message;
}

function reset() {
  turns = [{ way: RIGHT, steps: 1 }];
  wanted = [];
  stop('Eat as much as you can in 600 steps. Press an arrow key to start.');
  draw();
}

function start() {
  if (timer || countSteps() >= MOST_STEPS) return;

  timer = setInterval(step, STEP_MS);
  status.textContent = 'Space pauses, and Enter starts again.';
}

function turnTo(way) {
  const before = wanted.at(-1) ?? turns.at(-1).way;
  const isBackwards = Math.abs(before - way) === 2;

  if (!isBackwards && before !== way && wanted.length < 3) {
    wanted.push(way);
  }

  start();
}

document.addEventListener('keydown', (event) => {
  if (event.metaKey || event.ctrlKey || event.altKey) return;

  const way = KEYS[event.key];
  const isOnControl = event.target.closest('button, a, input');

  if (way && event.target.type !== 'radio') {
    event.preventDefault();
    turnTo(way);
    return;
  }

  if (event.key === ' ' && !isOnControl) {
    event.preventDefault();

    if (timer) {
      stop('Paused. An arrow key goes on.');
    } else {
      start();
    }
  }

  if (event.key === 'Enter' && !isOnControl) {
    reset();
  }
});

for (const button of document.querySelectorAll('[data-way]')) {
  button.addEventListener('pointerdown', () => turnTo(Number(button.dataset.way)));
  button.addEventListener('keydown', (event) => {
    if (event.key === ' ' || event.key === 'Enter') {
      event.preventDefault();
      turnTo(Number(button.dataset.way));
    }
  });
}

document.querySelector('#again').addEventListener('click', reset);

let touch = null;

board.addEventListener('pointerdown', (event) => {
  touch = event;
});

board.addEventListener('pointerup', (event) => {
  if (!touch) return;

  const [across, down] = [event.clientX - touch.clientX, event.clientY - touch.clientY];
  touch = null;

  if (Math.max(Math.abs(across), Math.abs(down)) < SWIPE_PX) return;

  if (Math.abs(across) > Math.abs(down)) {
    turnTo(across > 0 ? RIGHT : LEFT);
  } else {
    turnTo(down > 0 ? DOWN : UP);
  }
});

document.addEventListener('visibilitychange', () => {
  if (document.hidden && timer) {
    stop('Paused. An arrow key goes on.');
  }
});

reset();
