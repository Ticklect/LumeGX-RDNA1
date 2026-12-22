// The game's achievements on its page in the Steam library.
//
// Run by the launcher (steam_page.rs) in Steam's own "SharedJSContext", with __PAYLOAD__ in
// place: { app, rows: [{ id, name, about, secret, picture, earned, time, percent }],
// sessions: [[start, end]], minutes, lang, words }.
// Steam draws its own achievements card; this gives it the data, for this one shortcut only:
//   1. what that card reads (["achievements", app, ...] in the query cache of Steam's window)
//      is put there;
//   2. the page's list of sections, which leaves achievements out for a shortcut, has them;
//   3. the "all achievements" page, which asks the client itself, is answered;
//   4. the days it was played stand where the page says it knows nothing of a shortcut, and the
//      hours played in all and the last time are shown where Steam itself has fewer.
// Nothing is written to Steam's files, nothing is sent anywhere, no Steam achievement is
// touched, and closing Steam ends it. Run again, it only takes the new data. It answers with
// what it found; whatever it does not find (a changed Steam) it leaves alone.
//
// Steam changes how its scripts are packed (webpack until November 2026, native modules since),
// so no module of its is looked for: the cache and the page are found in the tree React keeps
// of the window, the rest are Steam's globals. That Steam can be reached this way, and that the
// page has sections, is known from Cinder Deck (Apache-2.0), NativeGameLink for Steam and
// Millennium (MIT); the code here is its own.
(() => {
  'use strict';
  const payload = __PAYLOAD__;
  const state = (window.__LUMEGX__ ||= {});
  const changed = JSON.stringify(state.payload) !== JSON.stringify(payload);
  state.payload = payload;
  const app = payload.app;
  const mine = (id) => Number(id) === state.payload.app;
  const report = { data: false, page: false, sections: false };

  // ---- the pictures ----
  // Steam makes an address of an icon's name: ours are pictures already.
  const pictures = () => {
    const urls = window.urlStore;
    if (state.pictures || typeof urls?.BuildCachedAchievementIconURL !== 'function') return;
    const build = urls.BuildCachedAchievementIconURL;
    urls.BuildCachedAchievementIconURL = function (id, name, ...rest) {
      return mine(id) && String(name).startsWith('data:') ? name : build.call(this, id, name, ...rest);
    };
    state.pictures = true;
  };

  // ---- React's tree of Steam's windows ----
  const documents = () => {
    const out = [document];
    try { window.g_PopupManager?.m_mapPopups?.forEach((p) => { const d = (p.window ?? p.m_popup)?.document; if (d) out.push(d); }); } catch { /* closing */ }
    return out;
  };
  // What `pick` finds first, going down the tree.
  const search = (pick) => {
    for (const d of documents()) {
      const node = [...d.querySelectorAll('body > div, body > div > div')].find((e) => Object.keys(e).some((k) => k.startsWith('__react')));
      if (!node) continue;
      let root = node[Object.keys(node).find((k) => k.startsWith('__reactContainer$') || k.startsWith('__reactFiber$'))];
      while (root?.return) root = root.return;
      for (const start of [root, root?.alternate]) {
        const stack = [start];
        for (let seen = 0; stack.length && seen < 200000; seen++) {
          const fiber = stack.pop();
          if (!fiber) continue;
          const found = pick(fiber);
          if (found) return found;
          stack.push(fiber.sibling, fiber.child);
        }
      }
    }
    return null;
  };

  // ---- 1. the card's data ----
  // As fresh as from three weeks ahead: Steam asks its servers about what has grown old, and
  // those know nothing of a shortcut and would answer with none.
  const AHEAD = 20 * 86400e3;
  const fill = () => {
    const user = window.App?.m_CurrentUser?.strSteamID;
    const query = (state.query ||= search((f) => {
      const client = f.memoizedProps?.client;
      return typeof client?.setQueryData === 'function' && typeof client.getQueryCache === 'function' ? client : null;
    }));
    if (!query || !user) return false;
    const key = (...rest) => ['achievements', app, ...rest];
    const kept = query.getQueryState?.(key('user_achievements', user));
    if (!changed && kept?.data && kept.dataUpdatedAt > Date.now() + AHEAD / 2) return true;
    const { rows } = state.payload;
    const earned = rows.filter((r) => r.earned).length;
    const schema = {
      appid: app, language: '', schema_hash: 1, schema_version: 1,
      groups: [{
        id: 0, archived: false, developeronly: false, ispublic: true, dlcappid: 0, order: -1,
        achievements: rows.map((r) => ({
          internal_key: r.id, api_name: String(r.id), name: r.name, description: r.about, hidden: r.secret && !r.earned,
          archived: false, icon_achieved: r.picture, icon_unachieved: r.picture, groupid: 0,
          ...(!r.earned && r.percent > 0 ? { min_progress: 0, max_progress: 100 } : {}),
        })),
      }],
    };
    // Kept while no page shows them (Steam drops those after some minutes).
    query.setQueryDefaults?.(['achievements', app], { gcTime: Infinity });
    const put = (data, ...rest) => query.setQueryData(key(...rest), data, { updatedAt: Date.now() + AHEAD });
    put(schema, 'schema_v2');
    put(schema, 'schema');
    put({ percentages: {} }, 'globalpercentages');
    put(null, 'local_user_achievements', user);
    put({
      appid: app, steamid: user, schema_hash: 1,
      achievements: Object.fromEntries(rows.map((r) => [r.id, { internal_key: r.id, unlocked: r.earned, unlock_time: r.time, progress: r.percent }])),
      groups: { 0: { groupid: 0, is_achievable: true, completed_achievements: earned, is_completed: earned === rows.length, time_completed: undefined } },
    }, 'user_achievements', user);
    return true;
  };

  // ---- 3. the "all achievements" page ----
  // What the client's asking is answered with: always this run's own, whichever version of the
  // launcher put the asking in its place.
  state.answer = () => {
    const rgAchievements = state.payload.rows.map((r) => ({
      strID: String(r.id), strName: r.name, strDescription: r.about, strImage: r.picture, bAchieved: r.earned, bHidden: r.secret && !r.earned,
      rtUnlocked: r.time, flAchieved: 0, flMinProgress: 0, flCurrentProgress: r.earned ? 0 : r.percent, flMaxProgress: !r.earned && r.percent > 0 ? 100 : 0,
    }));
    return { result: 1, message: '', data: { rgAchievements } };
  };
  const page = () => {
    const apps = window.SteamClient?.Apps;
    if (state.answers) return true;
    if (typeof apps?.GetMyAchievementsForApp !== 'function') return false;
    const asked = apps.GetMyAchievementsForApp;
    apps.GetMyAchievementsForApp = function (id, ...rest) {
      return mine(id) ? Promise.resolve(state.answer()) : asked.call(this, id, ...rest);
    };
    state.answers = true;
    return true;
  };

  // ---- 4. the days played ----
  const played = () => {
    const { lang, words, sessions } = state.payload;
    const day = (t) => { const d = new Date(t * 1000); return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime(); };
    const days = new Map();
    for (const [from, to] of sessions ?? []) {
      if (to - from < 60) continue;
      const on = days.get(day(from)) ?? { seconds: 0, runs: 0 };
      on.seconds += to - from;
      on.runs++;
      days.set(day(from), on);
    }
    const today = day(Date.now() / 1000);
    const write = new Intl.DateTimeFormat(lang, { weekday: 'long', day: 'numeric', month: 'long' });
    return [...days].sort((a, b) => b[0] - a[0]).slice(0, 12).map(([at, { seconds, runs }]) => {
      const minutes = Math.round(seconds / 60);
      const long = minutes < 60 ? `${minutes} min` : `${Math.floor(minutes / 60)} h${minutes % 60 ? ` ${minutes % 60} min` : ''}`;
      const text = (runs > 1 ? words.runs : words.run).replace('{0}', long).replace('{1}', runs);
      return {
        title: at === today ? words.today : at > today - 1.5 * 86400e3 ? words.yesterday : write.format(at),
        text, earned: state.payload.rows.filter((r) => r.earned && day(r.time) === at),
      };
    });
  };
  const element = (d, style, text) => {
    const e = d.createElement('div');
    e.style.cssText = style;
    if (text !== undefined) e.textContent = text;
    return e;
  };
  // Draws them at the end of the page's left column: beside the column that holds the
  // achievements card.
  const draw = (instance) => {
    if (!mine(instance?.props?.overview?.appid)) return;
    const days = played();
    let card = null;
    const stack = [instance._reactInternals?.child];
    while (stack.length && !card) {
      const f = stack.pop();
      if (!f) continue;
      if (f.memoizedProps?.name === 'achievements' && f.memoizedProps.parent === instance) card = f;
      else stack.push(f.sibling, f.child);
    }
    let right = card?.return;
    while (right && right.stateNode?.nodeType !== 1) right = right.return;
    const left = right?.stateNode?.nextElementSibling;
    if (!left) return;
    const old = left.querySelector(':scope > [data-lumegx]');
    // None any more: the launcher that fills the page now is of a folder not played from.
    if (!days.length) {
      old?.remove();
      return;
    }
    const drawn = JSON.stringify(days.map((d) => [d.title, d.text, d.earned.length]));
    if (old?.dataset.lumegx === drawn) return;
    const d = left.ownerDocument;
    // A block of its own beside the other column, which floats.
    const box = element(d, 'display:flow-root;margin:0 0 24px;color:#dcdedf;font-size:14px');
    box.dataset.lumegx = drawn;
    const head = 'font-size:14px;letter-spacing:.06em;text-transform:uppercase;color:#8b929a;';
    box.append(element(d, `${head}margin:0 0 14px`, state.payload.words.activity));
    for (const one of days) {
      const line = element(d, 'display:flex;align-items:center;gap:12px;margin:0 0 8px');
      line.append(element(d, `${head}font-size:12px;font-weight:600;white-space:nowrap`, one.title), element(d, 'flex:1;height:1px;background:rgba(139,146,154,.28)'));
      const card = element(d, 'margin:0 0 26px;padding:13px 14px;border-radius:3px;background:rgba(103,112,123,.18)');
      card.append(element(d, 'font-weight:600', one.text));
      if (one.earned.length) {
        const row = element(d, 'display:flex;flex-wrap:wrap;gap:8px;margin-top:12px');
        for (const r of one.earned) {
          const image = d.createElement('img');
          image.src = r.picture;
          image.title = `${r.name}\n${r.about}`;
          image.style.cssText = 'width:40px;height:40px';
          row.append(image);
        }
        card.append(row);
      }
      box.append(line, card);
    }
    old?.remove();
    left.append(box);
  };
  // Steam counts what was started from it; the launcher counts every run.
  const hours = () => {
    const { minutes, sessions } = state.payload;
    if (!minutes) return;
    const last = sessions.at(-1)?.[1] ?? 0;
    // The lists read the one, the bar under the page's picture the other.
    for (const [of, played, when] of [
      [window.appStore?.GetAppOverviewByAppID?.(state.payload.app), 'minutes_playtime_forever', 'rt_last_time_played'],
      [window.appDetailsStore?.GetAppDetails?.(state.payload.app), 'nPlaytimeForever', 'rtLastTimePlayed'],
    ]) {
      if (!of) continue;
      if (!(of[played] >= minutes)) of[played] = minutes;
      if (!(of[when] >= last)) of[when] = last;
    }
  };

  // ---- 2. the page's sections ----
  // A game's page is a component of Steam's with a method that lists its sections: found when a
  // page is open, its class is given a method that adds ours.
  const pageOpen = () => search((f) => (f.stateNode && typeof f.stateNode === 'object' && typeof f.stateNode.GetSections === 'function' ? f.stateNode : null));
  // What the class calls: always this run's own.
  state.draw = (instance) => {
    if (mine(instance?.props?.overview?.appid)) hours();
    draw(instance);
  };
  state.played = played;
  const sections = () => {
    const instance = pageOpen();
    if (state.sections) {
      // Its list of sections is only asked for as it is drawn.
      if (instance && changed) instance.forceUpdate?.();
      if (instance) state.draw(instance);
      return true;
    }
    if (!instance) return false;
    const type = Object.getPrototypeOf(instance);
    const list = type.GetSections;
    type.GetSections = function (overview, details) {
      const own = list.call(this, overview, details);
      if (!mine(overview?.appid) || !(own instanceof Set) || own.has('achievements')) return own;
      const days = state.played().length > 0;
      // The same list for the same list: the page looks whether it changed.
      if (this.__lumegx?.own !== own || this.__lumegx.days !== days) {
        const ours = new Set([...own, 'achievements']);
        if (days) ours.delete('nonsteam');
        this.__lumegx = { own, days, ours };
      }
      return this.__lumegx.ours;
    };
    for (const name of ['componentDidMount', 'componentDidUpdate']) {
      const own = type[name];
      type[name] = function (...args) {
        own?.apply(this, args);
        try { state.draw(this); } catch { /* the page is as Steam has it */ }
      };
    }
    state.sections = true;
    instance.forceUpdate?.();
    return true;
  };

  try {
    pictures();
    report.page = page();
    report.data = fill();
    hours();
    report.sections = sections();
    // The page is looked for while none has been open yet, and only while a window of Steam's
    // is in sight.
    clearInterval(state.look);
    if (!report.sections) {
      state.look = setInterval(() => {
        try {
          if (!documents().slice(1).some((d) => d.visibilityState === 'visible')) return;
          if (sections()) clearInterval(state.look);
        } catch { /* the next look */ }
      }, 1500);
    }
  } catch (e) {
    report.error = String(e?.message ?? e).slice(0, 200);
  }
  return JSON.stringify(report);
})()
