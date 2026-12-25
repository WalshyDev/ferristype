// Opens the built site in a real browser and checks that every program on it draws its output.
// node tests/browsers.mjs <chromium|firefox|webkit|chrome|msedge> [folder for screenshots]
import { createServer } from 'node:http';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { extname, join } from 'node:path';
import * as playwright from 'playwright';

const SITE = 'dist';
const PAGES = ['index.html', 'play.html', 'maze.html'];
const TYPES = {
  '.html': 'text/html', '.css': 'text/css', '.js': 'text/javascript', '.svg': 'image/svg+xml', '.woff2': 'font/woff2',
};
/** Less than this is a stray speck and not a line of text. */
const FEWEST_PIXELS = 40;
const MOST_MOVED = 60;
/** No letter of a program is this wide, so a longer line of colour goes through the text. */
const WIDEST_LINE = 20;
/** The font draws these messages in other ways than what programs print. */
const FAILING_PROGRAMS = [
  'println!("{}", 2147483647 + 1);',
  'let crabs = 1; crabs = 2; println!("{crabs} crabs");',
  'for i in 0..400 { println!("{}", i * i * i); }',
];
/** Games write what somebody did into an array, and these are as long as they get. */
const LONG_GAMES = {
  'play.html': Array(32).fill([201, 302, 403, 302]).flat(),
  'maze.html': Array(50).fill([101, 201]).flat(),
};

const [name = 'chromium', shots] = process.argv.slice(2);

function serve() {
  const server = createServer(async (request, response) => {
    const path = new URL(request.url, 'http://localhost').pathname.slice(1);

    try {
      const body = await readFile(join(SITE, path));
      response.writeHead(200, { 'content-type': TYPES[extname(path)] ?? 'application/octet-stream' });
      response.end(body);
    } catch {
      response.writeHead(404);
      response.end();
    }
  });

  return new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => resolve(server));
  });
}

function launch() {
  const isChannel = name === 'chrome' || name === 'msedge';

  // with a window, because Chrome without one puts glyphs in other places
  return isChannel
    ? playwright.chromium.launch({ channel: name, headless: false })
    : playwright[name].launch();
}

/** The program itself is the first line, and everything below it comes from the font's rules. */
function findOutput(program) {
  return program.evaluate((element) => {
    const box = element.getBoundingClientRect();
    const style = getComputedStyle(element);
    const scale = box.width / element.offsetWidth;
    const [line, left, top] = [style.lineHeight, style.paddingLeft, style.paddingTop].map((size) => parseFloat(size) * scale);

    return {
      x: Math.floor(box.left + scrollX + Math.max(left - 6, 0)),
      y: Math.floor(box.top + scrollY + top + line * 1.15),
      width: Math.floor(Math.min(box.width - left, 400)),
      height: Math.floor(line * (Number(style.getPropertyValue('--rows')) - 0.15)),
    };
  });
}

/**
 * Counts the pixels in parts of a picture that are not the background, which is in the corner of each part, and finds the
 * longest line of them.
 */
function measureInk(page, picture, parts) {
  return page.evaluate(async ([source, boxes]) => {
    const image = new Image();
    image.src = source;
    await image.decode();

    const canvas = document.createElement('canvas');
    canvas.width = image.width;
    canvas.height = image.height;
    const context = canvas.getContext('2d');
    context.drawImage(image, 0, 0);

    return boxes.map((box) => {
      const { data } = context.getImageData(box.x, box.y, box.width, box.height);
      let ink = 0;
      let line = 0;
      let longest = 0;

      for (let i = 0; i < data.length; i += 4) {
        const difference = Math.abs(data[i] - data[0]) + Math.abs(data[i + 1] - data[1]) + Math.abs(data[i + 2] - data[2]);

        if (i % (box.width * 4) === 0 || difference <= 60) {
          line = 0;
        }

        if (difference > 60) {
          ink += 1;
          line += 1;
          longest = Math.max(longest, line);
        }
      }

      return { ink, longest };
    });
  }, [`data:image/png;base64,${picture.toString('base64')}`, parts]);
}

/** Adds an error for each program that draws nothing, and returns the picture. */
async function findBlanks(page, programs, errors, path) {
  const labels = await Promise.all(programs.map((program) => program.getAttribute('aria-label')));
  const parts = await Promise.all(programs.map(findOutput));
  const picture = await page.screenshot({ fullPage: true });

  for (const [i, { ink }] of (await measureInk(page, picture, parts)).entries()) {
    if (ink < FEWEST_PIXELS) {
      errors.push(`${path}: "${labels[i]}" draws no output`);
    }
  }

  return picture;
}

/** Adds an error for each message that is not there or has lines through it, and returns the picture. */
async function findBrokenMessages(page, programs, errors) {
  const elements = programs.slice(1, FAILING_PROGRAMS.length + 1);
  await Promise.all(elements.map((element, i) => element.evaluate((program, code) => {
    program.textContent = code;
  }, FAILING_PROGRAMS[i])));

  const parts = await Promise.all(elements.map(findOutput));
  const picture = await page.screenshot({ fullPage: true });

  for (const [i, { ink, longest }] of (await measureInk(page, picture, parts)).entries()) {
    if (ink < FEWEST_PIXELS) {
      errors.push(`"${FAILING_PROGRAMS[i]}" draws no message`);
    }

    if (longest > WIDEST_LINE) {
      errors.push(`"${FAILING_PROGRAMS[i]}" draws a line of ${longest} px through its message`);
    }
  }

  return picture;
}

async function check(browser, address, path) {
  const page = await browser.newPage({ viewport: { width: 1200, height: 900 } });
  const errors = [];
  page.on('pageerror', (error) => errors.push(`${path}: ${error.message}`));

  await page.goto(`${address}/${path}`);
  const time = await page.evaluate(async () => {
    await document.fonts.ready;
    document.body.getBoundingClientRect();

    return Math.round(performance.now());
  });
  // programs that nobody can see yet do not run, but the space for them has to be right
  const height = await page.evaluate(() => document.documentElement.scrollHeight);
  await page.addStyleTag({ content: '* { content-visibility: visible !important; }' });
  const moved = await page.evaluate(() => document.documentElement.scrollHeight) - height;

  if (Math.abs(moved) > MOST_MOVED) {
    errors.push(`${path}: the page is ${moved} px higher when all programs have run`);
  }

  const programs = await page.locator('.program').all();
  console.log(`${path}: ${programs.length} programs, laid out after ${time} ms`);

  const picture = await findBlanks(page, programs, errors, path);

  if (shots) {
    await mkdir(shots, { recursive: true });
    await writeFile(join(shots, `${name}-${path}.png`), picture);
  }

  if (path === 'index.html') {
    const messages = await findBrokenMessages(page, programs, errors);

    if (shots) {
      await writeFile(join(shots, `${name}-messages.png`), messages);
    }
  }

  if (LONG_GAMES[path]) {
    await programs[0].evaluate((element, game) => {
      element.textContent = element.textContent.trimEnd().replace(/(turns =|in) \[[^\]]*\]/, `$1 [${game.join(', ')}]`).padEnd(15900);
    }, LONG_GAMES[path]);
    const longPicture = await findBlanks(page, programs, errors, `${path} after a long game`);

    if (shots) {
      await writeFile(join(shots, `${name}-${path}-long.png`), longPicture);
    }
  }

  await page.close();

  return errors;
}

const server = await serve();
const browser = await launch();
const address = `http://127.0.0.1:${server.address().port}`;
const errors = [];

console.log(`${name} ${browser.version()}`);
for (const path of PAGES) {
  errors.push(...await check(browser, address, path));
}

await browser.close();
server.close();

if (errors.length > 0) {
  console.error(errors.join('\n'));
  process.exitCode = 1;
}
