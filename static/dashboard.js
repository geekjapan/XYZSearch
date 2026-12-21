// SPDX-License-Identifier: AGPL-3.0-or-later
(() => {
  'use strict';
  const byId = id => document.getElementById(id);
  const form = document.querySelector('form');
  const alert = document.querySelector('[role=alert]');
  const dashboard = byId('dashboard');
  const day = 86400;
  const numbers = new Intl.NumberFormat('ja-JP', { maximumFractionDigits: 1 });
  const n = number => numbers.format(number);
  const count = value => value == null ? '不明' : n(value) + ' 件';
  const timestamp = value => value ? new Date(value * 1000).toISOString().slice(0,16).replace('T',' ') : '不明';
  const date = value => timestamp(value).slice(5,10).replace('-', '/');
  const total = (rows, key) => rows.reduce((sum, row) => sum + row[key], 0);
  const labels = {
    completed:'完了', partially_completed:'部分完了', paused:'保留', running:'実行中', queued:'待機中',
    failed:'失敗', cancelled:'中止', not_run:'未巡回', not_built:'未構築', expired:'期限切れ',
    ready:'稼働中', unavailable:'取得不可', unconfigured:'未設定', unknown:'不明', empty:'未観測',
    interrupted:'実行中断', coverage_saturated:'探索条件の達成', frontier_exhausted:'候補の消化', page_budget:'ページ上限',
    challenge:'確認画面', robots:'取得制限', login_required:'ログイン要求', access_denied:'アクセス拒否',
    rate_limited:'頻度制限', indeterminate:'判別不能', timeout:'時間切れ', ssrf:'接続先の制限',
    upstream:'取得先の応答', redirect:'転送', validation:'入力不備', body:'本文の読取', fetch:'取得エラー',
  };
  let token = '', data, days = 7, panel = 'routes', revision = 0;

  function element(tag, text, style) {
    const el = document.createElement(tag);
    if (text != null) el.textContent = text;
    if (style) el.className = style;
    return el;
  }

  function block(title, subtitle, ...children) {
    const section = element('article', null, 'panel');
    const heading = element('div', null, 'section-head');
    heading.append(element('h2',title),element('p',subtitle));
    section.append(heading, ...children);
    return section;
  }

  function details(...lines) {
    const box = element('div',null,'detail');
    for (const text of lines) if (text) box.append(element('p',text));
    return box;
  }

  function table(headers, rows, style = 'stack') {
    const scroll = element('div', null, rows.length > 7 ? 'scroll long' : 'scroll');
    scroll.tabIndex = 0;
    const table = element('table', null, style);
    const head = table.createTHead().insertRow();
    for (const title of headers) {
      const th = element('th',title);
      th.scope = 'col';
      head.append(th);
    }
    const body = table.createTBody();
    for (const items of rows) {
      const row = body.insertRow();
      items.forEach((item,i) => {
        const cell = element(i ? 'td' : 'th');
        if (i) cell.dataset.label = headers[i];
        else cell.scope = 'row';
        cell.append(item);
        row.append(cell);
      });
    }
    scroll.append(table);
    return scroll;
  }

  function badge(status, text) {
    const color = ['ready','completed'].includes(status) ? '' :
      ['paused','failed','partially_completed','unavailable'].includes(status) ? ' wait' : ' grey';
    return element('span', text || labels[status] || '不明', 'badge' + color);
  }

  function summary(values) {
    const group = element('div',null,'summary');
    for (const [name, value] of Object.entries(values)) {
      const label = element('span',name);
      label.append(element('b',n(value)));
      group.append(label);
    }
    return group;
  }

  function bar(percent) {
    const namespace = 'http://www.w3.org/2000/svg';
    const svg = document.createElementNS(namespace,'svg');
    svg.setAttribute('viewBox','0 0 100 10');
    svg.setAttribute('aria-hidden','true');
    for (const width of [100,percent]) {
      const rect = document.createElementNS(namespace,'rect');
      rect.setAttribute('width',width);
      rect.setAttribute('height',10);
      rect.setAttribute('rx',5);
      svg.append(rect);
    }
    return svg;
  }

  const measures = [
    ['success','自前検索の成功率','successes','attempts'],
    ['empty','自前の 0 件率','empty','successes'],
    ['fallback','外部への切替率','fallbacks','decisions'],
    ['legacy','旧 Firecrawl 転送率','firecrawl','requests'],
    ['standby','予備系の利用率','standby','requests'],
  ];

  function ratio(rows, metric, tile) {
    const [key, name, numerator, denominator] = metric;
    const gateway = denominator === 'requests';
    const panel = element('div', null, tile ? 'tile' : 'day-value');
    if (tile) {
      panel.id = key;
      panel.append(element('h3',name));
    }
    if (!rows.length) {
      const reason = gateway && ['unconfigured','unavailable'].includes(data.gateway.state)
        ? labels[data.gateway.state] : !gateway && !data.history ? '集計なし' : '未観測';
      panel.append(element(tile ? 'strong' : 'span',reason,tile ? 'absent' : 'muted'));
      return panel;
    }
    const a = total(rows,numerator), b = total(rows,denominator);
    const score = element('div');
    if (b > 0 && !tile) panel.append(bar(100 * a / b));
    score.append(element('strong', b ? n(100 * a / b) + '%' : '対象なし', b ? '' : 'absent'),
      element('small', n(a) + ' / ' + n(b) + ' 件'));
    panel.append(score);
    return panel;
  }

  function routes(series) {
    const tiles = element('div',null,'tiles');
    function values(rows, tile) {
      return measures.map(metric => {
        const key = metric[3] === 'requests' ? 'gateway' : 'hours';
        return ratio(rows.flatMap(row => row[key]),metric,tile);
      });
    }
    tiles.append(...values(series,true));
    const rows = series.map(row => [date(row.day),...values([row],false)]);
    const gateway = data.gateway;
    const missing = total(series.flatMap(row => row.gateway),'missing_reason');
    const coverage = gateway.last ? '入口の観測期間　' + timestamp(gateway.first) + ' 〜 ' + timestamp(gateway.last) + ' UTC' :
      '入口の観測　' + (labels[gateway.state] || '未観測');
    byId('routes').replaceChildren(tiles,block('日別の検索経路','割合と件数（分子 / 分母）',
      table(['日付 UTC',...measures.map(item => item[1])], rows),
      details('成功率は自前の応答成功数 ÷ 自前の試行数。0 件率は正常に応答して 0 件だった回数 ÷ 自前の応答成功数。',
        '外部切替率は外部に切り替えた回数 ÷ 自前優先の検索で切替を判定した回数。旧 Firecrawl と予備系はそれぞれの転送数 ÷ 入口で分類できた全要求数。',
        coverage + (missing ? '　理由不明 ' + count(missing) : ''))));
  }

  function reasons(items) {
    return Object.entries(items || {}).filter(([,value]) => value > 0)
      .map(([key,value]) => (labels[key] || '不明') + ' ' + n(value));
  }

  function chips(items) {
    const result = element('div',null,'chips');
    for (const reason of reasons(items)) result.append(element('span',reason));
    if (!result.childNodes.length) result.textContent = '—';
    return result;
  }

  function indexRow(name, info, due) {
    const ready = info.state === 'ready';
    const generation = element('details');
    if (info.generation) generation.append(element('summary',info.generation.slice(0,12) + '…'),element('code',info.generation));
    const documents = ready ? (info.documents === 0 ? badge('ready','正常 0 件') : count(info.documents)) : badge(info.state);
    const languages = Object.entries(info.languages || {}).map(([lang,v]) =>
      (lang === 'unknown' ? '不明' : lang) + ' ' + n(v)).join(' · ');
    return [name,documents,languages || '—',info.generation ? generation : ready ? '世代管理なし' : '—',
      ready ? timestamp(info.updated_at) : '—', count(due)];
  }

  function indexes() {
    const { jobs, themes, truncated, unreadable } = data.crawl;
    const all = data.indexes.map(info => indexRow(info.kind === 'local' ? 'ローカル' : 'Wikipedia',info,info.due));
    const crawl = [];
    for (const theme of themes) {
      all.push(indexRow(theme.name,theme.index,theme.due));
      const item = theme.latest;
      const status = element('div');
      status.append(badge(item.state));
      if (item.reason) status.append(element('small', labels[item.reason]));
      const title = element('div',theme.name);
      title.append(element('small',theme.interval_hours ? theme.interval_hours + ' 時間ごと' : '手動'));
      crawl.push([title,status,count(item.successes),count(item.remaining),count(item.errors),chips(item.reasons),
        timestamp(item.completed_at)]);
    }
    const warnings = truncated || unreadable || jobs.unknown ?
      '件数上限または読取エラーのため、一部の記録を集計できません。' : '';
    byId('indexes').replaceChildren(
      block('稼働中の索引','最新の文書登録日時と再巡回の期限を過ぎた URL',
        table(['索引・テーマ','登録数','言語別件数','稼働世代','最終更新 UTC','更新待ち'], all, 'stack wide'),
        details(warnings,'更新予定の記録がない場合、更新待ちは不明です。')),
      block('テーマ別の直近の巡回',count(themes.length) + 'の登録テーマ',
        crawl.length ? table(['テーマ','状態','取得成功','未訪問','失敗','失敗理由','終了 UTC'],crawl,'stack wide') :
          details('参照できるテーマがありません。')),
      block('保存中のジョブ','期限内の巡回と一括取得の合計',
        summary({完了:jobs.completed,部分完了:jobs.partially_completed,実行中:jobs.running,待機中:jobs.queued,
          保留:jobs.paused,失敗:jobs.failed,中止:jobs.cancelled,不明:jobs.unknown}),
        summary({取得成功:jobs.successes,取得失敗:jobs.errors,未訪問:jobs.remaining}),
        details(jobs.remaining_unknown ? '未訪問数が不明なジョブ ' + count(jobs.remaining_unknown) + ' は未訪問数の合計から除外。' : '',
          '終了・保留の理由　' + (reasons(jobs.stops).join('、') || 'なし'),
          '取得失敗の内訳　' + (reasons(jobs.reasons).join('、') || 'なし'))));
  }

  function resources(series) {
    const hours = series.flatMap(row => row.hours);
    const tools = [...new Set(hours.flatMap(hour => Object.keys(hour.tools)))].sort();
    const usage = tools.map(tool => [tool,...series.map(({hours}) => hours.length ?
      n(hours.reduce((sum,hour) => sum + (hour.tools[tool] ?? 0), 0)) : '未観測')]);
    const samples = hours.map(hour => hour.sample).filter(Boolean).sort((a,b) => b.time-a.time);
    const rows = samples.map(item => [timestamp(item.time),
      item.cpu_percent == null ? '不明' : n(item.cpu_percent)+'%',
      item.rss_bytes == null ? '不明' : n(item.rss_bytes/2**20)+' MiB',
      item.disk_total_bytes && item.disk_used_bytes != null ? n(item.disk_used_bytes/2**30)+' / '+n(item.disk_total_bytes/2**30)+' GiB' : '不明']);
    byId('resources').replaceChildren(
      block('MCP ツール別の利用','許可済みツールの呼び出し回数、UTC 日別',
        usage.length ? table(['ツール',...series.map(row => date(row.day))], usage) :
          details(hours.length ? 'この期間の呼び出しは 0 件です。' : 'この期間の記録がありません。')),
      block('サーバー資源','1 分ごとに測定し、各時間帯の直近の値を表示',
        rows.length ? table(['観測 UTC','CPU 使用率','プロセスの常駐メモリ','ディスク使用量 / 容量'],rows) :
          details('この期間の記録がありません。'),
        details('CPU はホスト全体の前回測定からの使用率で、初回は不明です。ディスクはサーバー作業ディレクトリのファイルシステムです。')));
  }

  function render() {
    const today = Math.floor(data.now/day)*day;
    const series = Array.from({length:days}, (_, i) => {
      const start = today - i*day;
      return {
        day:start,
        hours:(data.history?.hours || []).filter(h => h.hour >= start && h.hour < start + day),
        gateway:(data.gateway.days || []).filter(row => row.day === start),
      };
    });
    byId('timestamp').textContent = timestamp(data.now) + ' UTC 更新';
    byId('range').textContent = panel === 'indexes' ? '現在の稼働世代と保存中の巡回状況' :
      date(series.at(-1).day) + ' 〜 ' + date(today) + ' UTC' +
      (data.history ? '　サーバー観測開始 ' + timestamp(data.history.started) : '');
    dashboard.querySelector('.period').hidden = panel === 'indexes';
    for (const button of dashboard.querySelectorAll('[data-days]')) {
      button.setAttribute('aria-pressed',String(Number(button.dataset.days) === days));
    }
    for (const button of dashboard.querySelectorAll('[data-panel]')) {
      const active = button.dataset.panel === panel;
      button.setAttribute('aria-pressed',String(active));
      byId(button.dataset.panel).hidden = !active;
    }
    const warnings = [];
    if (panel !== 'indexes') {
      if (!data.history) warnings.push('時系列の集計が無効、または利用できません。');
      if (data.history?.dropped) warnings.push('起動後に記録できなかった操作 ' + count(data.history.dropped) + '。');
    }
    if (panel === 'routes') {
      if (data.gateway.state === 'stale') warnings.push('入口の最新記録は 24 時間以上前です。');
      if (data.gateway.unclassified) warnings.push('入口で分類できなかった ' + count(data.gateway.unclassified) + ' は転送率の分母から除外しています。');
    }
    byId('notice').textContent = warnings.join(' ');
    byId('notice').hidden = !warnings.length;
    if (panel === 'indexes') indexes();
    if (panel === 'routes') routes(series);
    if (panel === 'resources') resources(series);
  }

  function close() {
    revision++;
    token = '';
    data = undefined;
    byId('token').value = '';
    dashboard.replaceChildren();
    dashboard.hidden = byId('actions').hidden = true;
    byId('signin').hidden = false;
    byId('timestamp').textContent = '';
    alert.hidden = true;
  }

  async function load() {
    const version = ++revision;
    const submit = form.querySelector('button');
    byId('refresh').disabled = submit.disabled = true;
    alert.hidden = true;
    try {
      const response = await fetch('/api/v1/admin/dashboard', {
        cache:'no-store',credentials:'omit',redirect:'error', headers:{Authorization:'Bearer ' + token},
      });
      if (!response.ok) throw response.status;
      const result = await response.json();
      if (version !== revision) return;
      data = result;
      dashboard.replaceChildren(byId('layout').content.cloneNode(true));
      render();
      byId('signin').hidden = true;
      dashboard.hidden = byId('actions').hidden = false;
    } catch (error) {
      if (version !== revision) return;
      close();
      alert.textContent = error === 401 ? '管理者のトークンを確認してください。' : '運用状況を取得できません。時間をおいて再度お試しください。';
      alert.hidden = false;
    } finally {
      byId('refresh').disabled = submit.disabled = false;
    }
  }
  form.addEventListener('submit', event => {
    event.preventDefault();
    token = byId('token').value;
    byId('token').value = '';
    load();
  });
  dashboard.addEventListener('click', event => {
    const button = event.target.closest('button');
    if (!button) return;
    if (button.dataset.panel) panel = button.dataset.panel;
    if (button.dataset.days) days = Number(button.dataset.days);
    render();
  });
  byId('exit').addEventListener('click',close);
  byId('refresh').addEventListener('click',load);
  window.addEventListener('pagehide',close);
})();
