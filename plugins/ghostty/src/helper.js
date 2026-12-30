// The helper the Ghostty plugin runs with `osascript -l JavaScript`: one JSON
// request per input line, one JSON answer per output line: {"ok": value} or
// {"err": "not_running" | "denied" | "gone" | "failed", "message": "..."}.
// It never launches Ghostty: every request first checks that it runs. It
// never uses the clipboard.
ObjC.import('Foundation');

function run() {
  const app = Application('Ghostty');
  const input = $.NSFileHandle.fileHandleWithStandardInput;
  const output = $.NSFileHandle.fileHandleWithStandardOutput;
  const send = (value) => output.writeData($(JSON.stringify(value) + '\n').dataUsingEncoding($.NSUTF8StringEncoding));
  let buffer = '';
  for (;;) {
    const data = input.availableData;
    if (data.length == 0) return;
    buffer += $.NSString.alloc.initWithDataEncoding(data, $.NSUTF8StringEncoding).js;
    let end;
    while ((end = buffer.indexOf('\n')) >= 0) {
      const line = buffer.slice(0, end);
      buffer = buffer.slice(end + 1);
      try {
        const answer = serve(app, JSON.parse(line));
        send({ok: answer === undefined ? null : answer});
      } catch (e) {
        send(fault(e));
      }
    }
  }
}

function fault(e) {
  const message = String((e && e.message) || e);
  if (message === 'not_running') return {err: 'not_running', message};
  if (/-1743|not authori[sz]ed|not allowed to send/i.test(message)) return {err: 'denied', message};
  if (/-1728|-1719|can.t get|invalid index/i.test(message)) return {err: 'gone', message};
  return {err: 'failed', message};
}

// Bulk reads: one Apple event per property over all windows, tabs and
// terminals. A window opened or closed between two reads misaligns them;
// read again then.
function snapshot(app) {
  for (let attempt = 0; ; attempt++) {
    try {
      const w = app.windows;
      const wid = w.id(), wname = w.name(), tid = w.tabs.id(), tname = w.tabs.name();
      const xid = w.tabs.terminals.id(), xname = w.tabs.terminals.name(), xtty = w.tabs.terminals.tty();
      return {
        version: app.version(),
        windows: wid.map((id, a) => ({id, name: wname[a], tabs: tid[a].map((id, b) => ({
          id, name: tname[a][b],
          terminals: xid[a][b].map((id, c) => ({id, name: xname[a][b][c], tty: xtty[a][b][c]})),
        }))})),
      };
    } catch (e) {
      if (attempt == 2 || !(e instanceof TypeError)) throw e;
    }
  }
}

function element(app, r) {
  const window = app.windows.byId(r.window);
  if (r.kind == 'window') return window;
  if (r.kind == 'tab') return window.tabs.byId(r.id);
  return app.terminals.byId(r.id);
}

function serve(app, r) {
  if (!app.running()) throw new Error('not_running');
  const terminal = () => app.terminals.byId(r.terminal);
  switch (r.op) {
    case 'snapshot':
      return snapshot(app);
    case 'open': {
      const config = {};
      if (r.directory) config.initialWorkingDirectory = r.directory;
      if (r.command) config.command = r.command;
      const options = Object.keys(config).length ? {withConfiguration: config} : {};
      if (r.place == 'window') return app.newWindow(options).tabs[0].terminals[0].id();
      if (r.place == 'tab') return app.newTab(Object.assign({in: app.windows.byId(r.window)}, options)).terminals[0].id();
      return app.split(terminal(), Object.assign({direction: 'right'}, options)).id();
    }
    case 'focus': {
      const target = element(app, r);
      if (r.kind == 'terminal') return app.focus(target);
      if (r.kind == 'tab') app.selectTab(target);
      return app.activateWindow(app.windows.byId(r.window));
    }
    case 'close': {
      const target = element(app, r);
      if (r.kind == 'window') return app.closeWindow(target);
      if (r.kind == 'tab') return app.closeTab(target);
      return app.close(target);
    }
    case 'input':
      return app.inputText(r.text, {to: terminal()});
    case 'key': {
      const options = {to: terminal()};
      if (r.modifiers) options.modifiers = r.modifiers;
      return app.sendKey(r.key, options);
    }
    case 'action':
      return app.performAction(r.action, {on: terminal()});
    default:
      throw new Error('unknown op ' + r.op);
  }
}
