/* @ds-bundle: {"format":4,"namespace":"QS","components":[{"name":"Button"},{"name":"FilterChip"},{"name":"StatusDot"},{"name":"Badge"},{"name":"ProductMark"},{"name":"OptionCard"},{"name":"FieldList"},{"name":"AgentCallout"},{"name":"EvidenceList"},{"name":"TierChip"},{"name":"RingChip"},{"name":"RuleState"},{"name":"AiLabel"},{"name":"Countdown"},{"name":"AccuracyMeter"},{"name":"TextInput"},{"name":"Textarea"},{"name":"Table"},{"name":"Pagination"},{"name":"Select"},{"name":"CodeBlock"},{"name":"Drawer"},{"name":"Icon"},{"name":"IconButton"},{"name":"SegmentedControl"},{"name":"Tabs"},{"name":"KindMark"},{"name":"ArtifactCard"},{"name":"ObjectRef"},{"name":"Prose"},{"name":"CommentThread"},{"name":"ThreadCard"},{"name":"CommentPin"},{"name":"ActivityLog"},{"name":"ActivityChip"},{"name":"SearchBox"},{"name":"SectionNav"},{"name":"SettingRow"},{"name":"StatePill"},{"name":"CitedAnswer"},{"name":"SuggestionCard"},{"name":"BriefCard"},{"name":"QueuedNote"},{"name":"StepRow"},{"name":"ChatRow"},{"name":"DiscussButton"},{"name":"Popover"},{"name":"CandidateChip"},{"name":"CandidateSet"},{"name":"ModelPicker"},{"name":"CandidateEditor"},{"name":"QuarkLoader"},{"name":"StatTile"},{"name":"Meter"},{"name":"Menu"},{"name":"ScopeMark"},{"name":"ScopeStrip"},{"name":"AlarmRow"},{"name":"StackBar"},{"name":"GroupChip"},{"name":"NodeCard"},{"name":"TreeCell"},{"name":"LineChart"},{"name":"HostColumn"},{"name":"WorkerChip"},{"name":"MapLinks"},{"name":"Lane"},{"name":"LaneCard"},{"name":"EventSpark"},{"name":"CostBar"},{"name":"CostKey"},{"name":"SlotTrack"}]} */
(function () {
  var h = window.React.createElement;
  var F = window.React.Fragment;
  function cx() { return Array.prototype.filter.call(arguments, Boolean).join(' '); }
  function rest(props, omit) { var o = {}; for (var k in props) if (omit.indexOf(k) < 0) o[k] = props[k]; return o; }

  function Button(p) {
    var variant = p.variant || 'secondary';
    return h('button', Object.assign({ type: 'button' }, rest(p, ['variant', 'size', 'className', 'children']), {
      className: cx('qs-btn', 'qs-btn-' + variant, p.size === 'lg' && 'qs-btn-lg', p.className)
    }), p.children);
  }

  function FilterChip(p) {
    return h('button', { type: 'button', className: 'qs-chip', 'aria-pressed': p.selected ? 'true' : 'false', onClick: p.onClick },
      p.label, p.count != null ? h('span', { className: 'qs-chip-count' }, p.count) : null);
  }

  function StatusDot(p) {
    return h('span', { className: 'qs-dot qs-dot-' + (p.status || 'idle'), role: p.label ? 'img' : undefined, 'aria-label': p.label, 'aria-hidden': p.label ? undefined : 'true' });
  }

  function Badge(p) { return h('span', { className: 'qs-badge qs-badge-' + (p.tone || 'neutral') }, p.children); }

  // Brand cell marks, small-size drawings (the Logos assets' -small files), in currentColor.
  var MARK_FRAME = 'M60 12 H36 Q12 12 12 36 V64 Q12 88 36 88 H64 Q88 88 88 64 V40';
  var MARK_FIGURES = {
    'quark-systems': [['circle', { cx: 50, cy: 50, r: 14 }]],
    quark: [['circle', { cx: 40, cy: 60, r: 11 }], ['circle', { cx: 80, cy: 20, r: 13 }]],
    gluon: [['path', { d: 'M36 36 H64 V64 H36 Z', fill: 'none', stroke: 'currentColor', strokeWidth: 11, strokeLinejoin: 'round' }]]
  };
  var MARK_NAMES = { 'quark-systems': 'Quark Systems', quark: 'Quark', gluon: 'Gluon' };
  function MarkGlyph(p) {
    var figs = MARK_FIGURES[p.product] || MARK_FIGURES.gluon;
    return h('svg', { width: p.size, height: p.size, viewBox: '0 0 100 100', 'aria-hidden': 'true', focusable: 'false' },
      h('path', { d: MARK_FRAME, fill: 'none', stroke: 'currentColor', strokeWidth: 15, strokeLinejoin: 'round' }),
      figs.map(function (f, i) { return h(f[0], Object.assign({ key: i, fill: 'currentColor' }, f[1])); }));
  }
  function ProductMark(p) {
    var product = MARK_NAMES[p.product] ? p.product : 'gluon';
    var name = p.name || MARK_NAMES[product];
    var tile = p.tile === true;
    return h('span', { className: cx('qs-mark', 'qs-mark-' + product, !tile && 'qs-mark-bare') },
      tile ? h('span', { className: 'qs-mark-tile', 'aria-hidden': 'true' }, h(MarkGlyph, { product: product, size: 15 }))
           : h('span', { className: 'qs-mark-glyph', 'aria-hidden': 'true' }, h(MarkGlyph, { product: product, size: p.size || 20 })),
      p.showName === false ? h('span', { className: 'qs-sr' }, name) : h('span', null, name));
  }

  function OptionCard(p) {
    return h('label', { className: 'qs-option' },
      h('input', { type: 'radio', name: p.name, value: p.value, defaultChecked: p.checked }),
      h('span', { className: 'qs-option-body' },
        h('span', { className: 'qs-option-name' }, p.title, p.recommended ? h(Badge, { tone: 'agent' }, 'Recommended') : null),
        p.description ? h('span', { className: 'qs-option-desc' }, p.description) : null,
        p.why ? h('span', { className: 'qs-option-why' }, 'Why: ' + p.why) : null));
  }

  function FieldList(p) {
    return h('dl', { className: 'qs-fields' }, (p.fields || []).map(function (f, i) {
      return h(F, { key: i }, h('dt', null, f.label), h('dd', null, f.value));
    }));
  }

  function AgentCallout(p) {
    return h('section', { className: 'qs-callout', 'aria-label': p.label || 'Needs your call' },
      h('div', { className: 'qs-callout-head' }, h('span', { className: 'qs-label' }, p.label || 'Needs your call'), p.meta ? h('span', { className: 'qs-mono' }, p.meta) : null),
      h('span', { className: 'qs-callout-title' }, p.title),
      p.children,
      p.actions ? h('div', { className: 'qs-callout-actions' }, p.actions) : null);
  }

  function EvidenceList(p) {
    return h('ul', { className: 'qs-evidence', style: { listStyle: 'none', margin: 0, padding: 0 }, 'aria-label': p.label || 'Evidence' }, (p.items || []).map(function (it, i) {
      return h('li', { key: i, className: 'qs-evidence-row' },
        h(StatusDot, { status: it.status || 'idle' }),
        h('span', { className: 'qs-evidence-text' }, it.text, it.source ? h('span', { className: 'qs-evidence-src' }, it.source) : null),
        it.value ? h('span', { className: 'qs-evidence-value' }, it.value) : null);
    }));
  }

  var TIER_NAMES = ['Cleared', 'Advice', 'Board'];
  function TierChip(p) {
    var t = Math.max(0, Math.min(2, p.tier | 0));
    return h('span', { className: 'qs-tier qs-tier-' + t },
      h('span', { className: 'qs-tier-num' }, 'T' + t), p.compact ? null : TIER_NAMES[t]);
  }

  var RINGS = ['adopt', 'trial', 'assess', 'hold'];
  function RingChip(p) {
    var ring = RINGS.indexOf(p.ring) >= 0 ? p.ring : 'assess';
    var idx = RINGS.indexOf(ring);
    // Radar position as a glyph: center dot = Adopt, then rings outward to Hold. The active one is colored.
    var glyph = h('svg', { width: 18, height: 18, viewBox: '0 0 18 18', 'aria-hidden': 'true' },
      h('circle', { cx: 9, cy: 9, r: 2.2, className: idx === 0 ? 'r-on' : 'r-off', strokeWidth: 1 }),
      [4.4, 6.2, 8].map(function (r, i) {
        return h('circle', { key: i, cx: 9, cy: 9, r: r, fill: 'none', className: idx === i + 1 ? 'r-ring' : 'r-off', strokeWidth: idx === i + 1 ? 1.8 : 1 });
      }));
    return h('span', { className: 'qs-ring qs-ring-' + ring }, glyph, ring.charAt(0).toUpperCase() + ring.slice(1), p.name ? h('span', { style: { color: 'var(--ink-4)' } }, '· ' + p.name) : null);
  }

  var STATES = ['guidance', 'observation', 'enforcement'];
  function RuleState(p) {
    var s = STATES.indexOf(p.state) >= 0 ? p.state : 'guidance';
    var n = STATES.indexOf(s) + 1;
    return h('span', { className: 'qs-rule qs-rule-' + s },
      h('span', { className: 'qs-pips', 'aria-hidden': 'true' }, [0, 1, 2].map(function (i) { return h('span', { key: i, className: cx('qs-pip', i < n && 'qs-pip-on') }); })),
      s.charAt(0).toUpperCase() + s.slice(1));
  }

  var AI = { 'ai-drafted': ['drafted', 'AI-drafted'], 'ai-assisted': ['assisted', 'AI-assisted'], 'human-authored': ['human', 'Human-authored'] };
  function AiLabel(p) {
    var a = AI[p.involvement] || AI['human-authored'];
    return h('span', { className: 'qs-ai qs-ai-' + a[0] }, a[1]);
  }

  function Countdown(p) {
    var total = p.totalHours || 72, left = Math.max(0, p.hoursLeft == null ? total : p.hoursLeft);
    var pct = Math.round(100 * (total - left) / total);
    var leftText = left >= 24 ? Math.floor(left / 24) + 'd ' + (left % 24) + 'h' : left + 'h';
    return h('div', { className: cx('qs-clock', left <= total / 6 && 'qs-clock-soon') },
      h('div', { className: 'qs-clock-top' }, h('span', { className: 'qs-clock-left' }, leftText + ' left'), h('span', { className: 'qs-clock-of' }, 'of ' + (total >= 48 && total % 24 === 0 ? total / 24 + ' days' : total + 'h'))),
      h('div', { className: 'qs-clock-bar', role: 'progressbar', 'aria-valuemin': 0, 'aria-valuemax': 100, 'aria-valuenow': pct, 'aria-label': 'Time used' }, h('div', { className: 'qs-clock-fill', style: { width: pct + '%' } })),
      p.note ? h('span', { className: 'qs-clock-note' }, p.note) : null);
  }

  function AccuracyMeter(p) {
    var fp = p.falsePositiveRate || 0, th = p.threshold || 0.05, scale = Math.max(th * 2.5, fp * 1.2);
    var pass = fp <= th;
    var pctText = function (x) { return (Math.round(x * 1000) / 10) + '%'; };
    return h('div', { className: cx('qs-acc', pass ? 'qs-acc-pass' : 'qs-acc-fail') },
      h('div', { className: 'qs-acc-head' },
        h('span', { className: 'qs-acc-rate' }, pctText(fp)),
        h('span', { style: { color: 'var(--ink-3)', flexGrow: 1 } }, 'false positives over ' + (p.period || 'the last quarter')),
        h('span', { className: 'qs-acc-verdict' }, pass ? 'Under the ' + pctText(th) + ' bar' : 'Over the ' + pctText(th) + ' bar')),
      h('div', { className: 'qs-acc-track', role: 'img', 'aria-label': 'False-positive rate ' + pctText(fp) + ' against a ' + pctText(th) + ' threshold' },
        h('div', { className: 'qs-acc-fill', style: { width: Math.min(100, 100 * fp / scale) + '%' } }),
        h('div', { className: 'qs-acc-threshold', style: { left: (100 * th / scale) + '%' } })),
      h('div', { className: 'qs-acc-counts' },
        h('span', null, h('b', null, p.fired || 0), ' fired'),
        h('span', null, h('b', null, p.confirmed || 0), ' confirmed'),
        h('span', null, h('b', null, p.suppressed || 0), ' suppressed'),
        h('span', null, h('b', null, p.passed || 0), ' passed')));
  }

  /* TextInput / Textarea. One wrapper builds the label, control and foot; the control differs. */
  var ICONS = {
    search: h('svg', { viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', strokeWidth: 1.8, strokeLinecap: 'round', strokeLinejoin: 'round', 'aria-hidden': 'true' },
      h('circle', { cx: 11, cy: 11, r: 6.5 }), h('path', { d: 'M20 20l-4.2-4.2' })),
    filter: h('svg', { viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', strokeWidth: 1.8, strokeLinecap: 'round', strokeLinejoin: 'round', 'aria-hidden': 'true' },
      h('path', { d: 'M4 6h16M7 12h10M10 18h4' })),
    clear: h('svg', { viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', strokeWidth: 1.8, strokeLinecap: 'round', strokeLinejoin: 'round', 'aria-hidden': 'true' },
      h('path', { d: 'M7 7l10 10M17 7L7 17' })),
    error: h('svg', { viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', strokeWidth: 1.8, strokeLinecap: 'round', strokeLinejoin: 'round', 'aria-hidden': 'true' },
      h('circle', { cx: 12, cy: 12, r: 8.5 }), h('path', { d: 'M12 8v5M12 16h.01' }))
  };
  var FIELD_KEYS = ['label', 'helper', 'error', 'required', 'maxLength', 'showCount', 'icon', 'clearable', 'onClear', 'size', 'className', 'id', 'value', 'defaultValue', 'onChange', 'invalid', 'maxHeight', 'rows', 'hideLabel'];

  function useFieldValue(p) {
    var controlled = p.value !== undefined;
    var st = window.React.useState(p.defaultValue == null ? '' : String(p.defaultValue));
    var value = controlled ? String(p.value == null ? '' : p.value) : st[0];
    function set(v, e) { if (!controlled) st[1](v); if (p.onChange) p.onChange(e); }
    return [value, set];
  }

  function Field(p, control, value) {
    var id = p.id || 'qs-field-' + window.React.useId().replace(/:/g, '');
    var helpId = id + '-help', errId = id + '-err', countId = id + '-count';
    var over = p.maxLength != null && value.length > p.maxLength;
    var invalid = !!p.error || !!p.invalid || over;
    var described = [p.helper && helpId, p.error && errId, p.showCount && countId].filter(Boolean).join(' ') || undefined;
    var ids = { id: id, invalid: invalid, described: described };
    var foot = (p.helper || p.error || p.showCount) ? h('div', { className: 'qs-field-foot' },
      p.error ? h('span', { className: 'qs-field-error', id: errId, role: 'alert' }, ICONS.error, h('span', null, p.error))
        : (p.helper ? h('span', { className: 'qs-field-help', id: helpId }, p.helper) : null),
      p.showCount ? h('span', { className: cx('qs-field-count', over && 'qs-field-count-over'), id: countId, 'aria-live': 'polite' },
        p.maxLength != null ? value.length + ' / ' + p.maxLength : String(value.length)) : null) : null;
    return h('div', { className: cx('qs-field', p.size === 'sm' && 'qs-field-sm', p.icon && 'qs-field-icon', p.clearable && 'qs-field-clearable', p.className) },
      p.label ? h('label', { className: cx('qs-field-label', p.hideLabel && 'qs-sr'), htmlFor: id }, p.label,
        p.required ? h('span', { className: 'qs-field-req', 'aria-hidden': 'true' }, '*') : null) : null,
      control(ids), foot);
  }

  function TextInput(p) {
    var vs = useFieldValue(p), value = vs[0], set = vs[1];
    var ref = window.React.useRef(null);
    return Field(p, function (ids) {
      return h('div', { className: 'qs-field-wrap' },
        p.icon ? h('span', { className: 'qs-field-lead' }, ICONS[p.icon] || ICONS.search) : null,
        h('input', Object.assign({ type: 'text' }, rest(p, FIELD_KEYS), {
          ref: ref, id: ids.id, className: 'qs-input', value: value,
          required: p.required || undefined, 'aria-invalid': ids.invalid ? 'true' : undefined,
          'aria-describedby': ids.described, 'aria-required': p.required ? 'true' : undefined,
          onChange: function (e) { set(e.target.value, e); }
        })),
        p.clearable && value && !p.disabled && !p.readOnly ? h('button', {
          type: 'button', className: 'qs-field-clear', 'aria-label': 'Clear ' + (p.label || 'field'),
          onClick: function () { set('', null); if (p.onClear) p.onClear(); if (ref.current) ref.current.focus(); }
        }, ICONS.clear) : null);
    }, value);
  }

  function Textarea(p) {
    var vs = useFieldValue(p), value = vs[0], set = vs[1];
    var ref = window.React.useRef(null);
    var maxH = p.maxHeight || 240;
    var atMax = window.React.useState(false);
    function grow() {
      var el = ref.current; if (!el) return;
      el.style.height = 'auto';
      var next = Math.min(el.scrollHeight + 2, maxH);
      el.style.height = next + 'px';
      atMax[1](el.scrollHeight + 2 > maxH);
    }
    window.React.useLayoutEffect(grow, [value, maxH]);
    return Field(p, function (ids) {
      return h('textarea', Object.assign({ rows: p.rows || 3 }, rest(p, FIELD_KEYS), {
        ref: ref, id: ids.id, className: cx('qs-input', 'qs-textarea', atMax[0] && 'qs-textarea-max'), value: value,
        required: p.required || undefined, 'aria-invalid': ids.invalid ? 'true' : undefined,
        'aria-describedby': ids.described, 'aria-required': p.required ? 'true' : undefined,
        onChange: function (e) { set(e.target.value, e); }
      }));
    }, value);
  }

  /* Table. Renders rows as given: sorting, paging and filtering are the consumer's; the table reports sort changes. */
  var R = window.React;
  function icon(d, extra) { return h('svg', Object.assign({ viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', strokeWidth: 1.8, strokeLinecap: 'round', strokeLinejoin: 'round', 'aria-hidden': 'true' }, extra), h('path', { d: d })); }
  var TICONS = {
    chevron: icon('M9 6l6 6-6 6'), up: icon('M12 18V6M7 11l5-5 5 5'), down: icon('M12 6v12M7 13l5 5 5-5'), both: icon('M8 10l4-4 4 4M8 14l4 4 4-4'),
    prev: icon('M15 6l-6 6 6 6'), next: icon('M9 6l6 6-6 6'), error: h('svg', { viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', strokeWidth: 1.8, strokeLinecap: 'round', strokeLinejoin: 'round', 'aria-hidden': 'true' }, h('circle', { cx: 12, cy: 12, r: 8.5 }), h('path', { d: 'M12 8v5M12 16h.01' }))
  };
  function useControlled(value, initial, onChange) {
    var st = R.useState(initial);
    var v = value !== undefined ? value : st[0];
    return [v, function (next) { if (value === undefined) st[1](next); if (onChange) onChange(next); }];
  }
  function fmtNum(n) { return typeof n === 'number' ? n.toLocaleString() : n; }

  function Cell(col, row, disabled) {
    var v = row[col.key];
    if (col.render) return col.render(row);
    if (col.type === 'number') return fmtNum(v);
    if (col.type === 'date') return v instanceof Date ? v.toLocaleString() : v;
    if (col.type === 'status') {
      if (v && typeof v === 'object') return h('span', { className: 'qs-status-cell' }, v.badge ? h(Badge, { tone: v.tone || 'neutral' }, v.label) : h(StatusDot, { status: v.status || 'idle' }), v.badge ? null : v.label);
      return v;
    }
    return v;
  }

  function Table(p) {
    var cols = p.columns || [], rows = p.rows || [];
    var rowKey = p.rowKey || function (r) { return r.id; };
    var exp = useControlled(p.expandedKeys, p.defaultExpandedKeys || [], p.onExpandedChange), expanded = exp[0], setExpanded = exp[1];
    var sel = useControlled(p.selectedKeys, [], p.onSelectionChange), selected = sel[0], setSelected = sel[1];
    var id = p.id || 'qs-table-' + R.useId().replace(/:/g, '');
    var expandable = !!p.renderDetail, selectable = !!p.selectable, state = p.state || 'ready';
    var disabledFn = p.isRowDisabled || function () { return false; };
    var wrapRef = R.useRef(null);
    var scrollTop = R.useState(0);
    var vh = R.useState(p.maxHeight || 0);
    var virt = p.virtualize && p.maxHeight && state === 'ready';
    var wrapW = R.useState(0);
    R.useEffect(function () {
      var el = wrapRef.current; if (!el || typeof ResizeObserver === 'undefined') return;
      var ro = new ResizeObserver(function () { wrapW[1](el.clientWidth); }); ro.observe(el); wrapW[1](el.clientWidth);
      return function () { ro.disconnect(); };
    }, []);
    R.useEffect(function () {
      if (!virt || !wrapRef.current) return;
      var el = wrapRef.current;
      function onScroll() { scrollTop[1](el.scrollTop); vh[1](el.clientHeight); }
      onScroll(); el.addEventListener('scroll', onScroll, { passive: true });
      return function () { el.removeEventListener('scroll', onScroll); };
    }, [virt]);

    var selectableKeys = rows.filter(function (r) { return !disabledFn(r); }).map(rowKey);
    var allSelected = selectableKeys.length > 0 && selectableKeys.every(function (k) { return selected.indexOf(k) >= 0; });
    var someSelected = !allSelected && selected.length > 0;
    var allRef = R.useRef(null);
    R.useEffect(function () { if (allRef.current) allRef.current.indeterminate = someSelected; }, [someSelected]);
    function toggleAll() { setSelected(allSelected ? [] : selectableKeys.slice()); }
    function toggleRow(k) { setSelected(selected.indexOf(k) >= 0 ? selected.filter(function (x) { return x !== k; }) : selected.concat([k])); }
    function toggleExpand(k) { setExpanded(expanded.indexOf(k) >= 0 ? expanded.filter(function (x) { return x !== k; }) : (p.singleExpand ? [k] : expanded.concat([k]))); }
    function sortFor(col) {
      if (!col.sortable) return null;
      var active = p.sort && p.sort.key === col.key;
      return { active: active, dir: active ? p.sort.dir : null };
    }
    function onSort(col) {
      var s = sortFor(col);
      var next = { key: col.key, dir: s.active && s.dir === 'asc' ? 'desc' : (s.active && s.dir === 'desc' && p.sortClears ? null : 'asc') };
      if (p.onSortChange) p.onSortChange(next.dir ? next : null);
    }

    var leadCols = (expandable ? 1 : 0) + (selectable ? 1 : 0);
    var nCols = cols.length + leadCols;
    var pinIndex = p.stickyFirstColumn ? 0 : -1;
    var linkCol = 0; for (var ci = 0; ci < cols.length; ci++) if (cols[ci].primary) { linkCol = ci; break; }

    // Column widths via colgroup: fixed px, or flexible (auto). table-layout is fixed, so "flex" columns share the rest.
    var fixedW = (expandable ? 36 : 0) + (selectable ? 40 : 0), flexN = 0;
    cols.forEach(function (c) { if (typeof c.width === 'number') fixedW += c.width; else if (!c.width) flexN++; });
    var minW = fixedW + flexN * (p.flexMinWidth || 160);
    var colgroup = h('colgroup', null,
      expandable ? h('col', { style: { width: '36px' } }) : null,
      selectable ? h('col', { style: { width: '40px' } }) : null,
      cols.map(function (c, i) { return h('col', { key: i, style: c.width ? { width: typeof c.width === 'number' ? c.width + 'px' : c.width } : undefined }); }));

    var head = h('thead', null, h('tr', null,
      expandable ? h('th', { scope: 'col', className: 'qs-th-expand' }, h('span', { className: 'qs-sr' }, 'Details')) : null,
      selectable ? h('th', { scope: 'col', className: 'qs-th-select' },
        h('input', { ref: allRef, type: 'checkbox', checked: allSelected, onChange: toggleAll, 'aria-label': allSelected ? 'Clear selection' : 'Select all ' + selectableKeys.length + ' rows', disabled: state !== 'ready' || selectableKeys.length === 0 })) : null,
      cols.map(function (c, i) {
        var s = sortFor(c);
        var ariaSort = s && s.active ? (s.dir === 'asc' ? 'ascending' : 'descending') : (c.sortable ? 'none' : undefined);
        var label = c.header;
        return h('th', { key: c.key, scope: 'col', 'aria-sort': ariaSort, className: cx('qs-th-' + (c.type || 'text'), i === pinIndex && 'qs-td-pin'), title: c.headerTitle },
          c.sortable ? h('button', { type: 'button', className: 'qs-th-sort', onClick: function () { onSort(c); }, 'aria-label': (c.ariaLabel || label) + (s.active ? ', sorted ' + (s.dir === 'asc' ? 'ascending' : 'descending') : ', not sorted') + '. Activate to sort ' + (s.active && s.dir === 'asc' ? 'descending' : 'ascending') },
            h('span', { className: 'qs-td-truncate' }, label), s.active ? (s.dir === 'asc' ? TICONS.up : TICONS.down) : h('span', { className: 'qs-sort-idle', style: { display: 'inline-flex' } }, TICONS.both))
            : label);
      })));

    function stateRow(body) { return h('tbody', null, h('tr', { className: 'qs-tr-state' }, h('td', { colSpan: nCols }, body))); }
    var body;
    if (state === 'loading') {
      var n = p.skeletonRows || 6;
      body = h('tbody', { 'aria-busy': 'true' }, Array.apply(null, Array(n)).map(function (_, i) {
        return h('tr', { key: i, className: 'qs-tr' },
          expandable ? h('td', { className: 'qs-td-expand' }) : null, selectable ? h('td', { className: 'qs-td-select' }) : null,
          cols.map(function (c, j) { return h('td', { key: j, className: cx(j === pinIndex && 'qs-td-pin') }, h('span', { className: 'qs-table-skel', style: { width: (c.type === 'number' ? 40 : 55 + ((i * 7 + j * 13) % 35)) + '%', marginLeft: c.type === 'number' ? 'auto' : 0 } })); }));
      }));
    } else if (state === 'error') {
      body = stateRow(h('div', { className: 'qs-table-state qs-table-state-error', role: 'alert' },
        h('span', { className: 'qs-table-state-title' }, TICONS.error, p.errorTitle || 'Could not load this list'),
        p.errorMessage ? h('span', null, p.errorMessage) : null,
        p.onRetry ? h(Button, { variant: 'secondary', onClick: p.onRetry }, p.retryLabel || 'Try again') : null));
    } else if (state === 'empty' || state === 'no-matches' || (state === 'ready' && rows.length === 0)) {
      var noMatch = state === 'no-matches';
      body = stateRow(h('div', { className: 'qs-table-state', role: 'status' },
        h('span', { className: 'qs-table-state-title' }, p.emptyTitle || (noMatch ? 'Nothing matches' : 'Nothing here yet')),
        h('span', null, p.emptyMessage || (noMatch ? 'Clear a filter or widen the search.' : '')),
        p.emptyAction || null));
    } else {
      var rowH = p.virtualize && p.virtualize.rowHeight || (p.density === 'dense' ? 35 : 45);
      var start = 0, end = rows.length, padTop = 0, padBottom = 0;
      if (virt) {
        var over = p.virtualize.overscan || 8;
        // Expanded rows add detailHeight each; keep a running offset so windowing stays exact.
        var dh = p.virtualize.detailHeight || 0;
        var offsets = [], y = 0;
        for (var i = 0; i < rows.length; i++) { offsets.push(y); y += rowH + (expanded.indexOf(rowKey(rows[i])) >= 0 ? dh : 0); }
        var top = scrollTop[0], bottom = top + (vh[0] || p.maxHeight);
        start = 0; while (start < rows.length - 1 && offsets[start + 1] < top) start++;
        end = start; while (end < rows.length && offsets[end] < bottom) end++;
        start = Math.max(0, start - over); end = Math.min(rows.length, end + over);
        padTop = offsets[start]; padBottom = y - (end < rows.length ? offsets[end] : y);
      }
      var trs = [];
      if (padTop) trs.push(h('tr', { key: '_top', className: 'qs-table-spacer', 'aria-hidden': 'true' }, h('td', { colSpan: nCols, style: { height: padTop + 'px' } })));
      for (var r = start; r < end; r++) (function (row, r) {
        var k = rowKey(row), isSel = selected.indexOf(k) >= 0, isExp = expandable && expanded.indexOf(k) >= 0, dis = disabledFn(row);
        var detailId = id + '-d-' + String(k).replace(/[^A-Za-z0-9_-]/g, '_');
        var href = p.rowHref ? p.rowHref(row) : null;
        var interactive = (expandable || p.onRowClick || href) && !dis;
        var anchorRef = href ? R.createRef() : null;
        function activate(e) {
          if (e && e.target && e.target.closest && e.target.closest('button, a, input, select, textarea, label')) return;
          if (href && e && (e.metaKey || e.ctrlKey || e.shiftKey)) { window.open(href, '_blank', 'noopener'); return; }
          if (p.onRowClick) p.onRowClick(row, e);
          else if (href) { var a = anchorRef.current; if (a) a.click(); else window.location.assign(href); }
          else if (expandable) toggleExpand(k);
        }
        trs.push(h('tr', {
          key: k, className: cx('qs-tr', isSel && 'qs-tr-selected', isExp && 'qs-tr-expanded', dis && 'qs-tr-disabled'),
          'aria-selected': selectable ? (isSel ? 'true' : 'false') : undefined, 'aria-disabled': dis ? 'true' : undefined,
          tabIndex: interactive ? 0 : undefined,
          onClick: interactive ? activate : undefined,
          onAuxClick: interactive && href ? function (e) { if (e.button === 1 && !(e.target.closest && e.target.closest('button, a, input, select, textarea, label'))) { e.preventDefault(); window.open(href, '_blank', 'noopener'); } } : undefined,
          onKeyDown: interactive ? function (e) { if ((e.key === 'Enter' || e.key === ' ') && e.target === e.currentTarget) { e.preventDefault(); activate(e); } } : undefined
        },
          expandable ? h('td', { className: 'qs-td-expand' }, h('button', { type: 'button', className: 'qs-table-disclose', 'aria-expanded': isExp ? 'true' : 'false', 'aria-controls': detailId, 'aria-label': (isExp ? 'Hide details of ' : 'Show details of ') + (p.rowLabel ? p.rowLabel(row) : k), disabled: dis, onClick: function (e) { e.stopPropagation(); toggleExpand(k); } }, TICONS.chevron)) : null,
          selectable ? h('td', { className: 'qs-td-select' }, h('input', { type: 'checkbox', checked: isSel, disabled: dis, 'aria-label': 'Select ' + (p.rowLabel ? p.rowLabel(row) : k), onClick: function (e) { e.stopPropagation(); }, onChange: function () { toggleRow(k); } })) : null,
          cols.map(function (c, j) {
            var text = c.truncate && typeof row[c.key] === 'string' ? row[c.key] : undefined;
            var content = c.type === 'action' ? h('div', { className: 'qs-row', onClick: function (e) { e.stopPropagation(); } }, Cell(c, row, dis)) : Cell(c, row, dis);
            // The primary cell holds a real anchor so middle-click, "open in new tab" and copy-link work there.
            if (href && j === linkCol && !dis) content = h('a', { ref: anchorRef, className: 'qs-td-link', href: href, onClick: p.onRowClick ? function (e) { if (!(e.metaKey || e.ctrlKey || e.shiftKey || e.button)) { e.preventDefault(); p.onRowClick(row, e); } } : undefined }, content);
            return h('td', { key: c.key, className: cx('qs-td-' + (c.type || 'text'), c.mono && 'qs-td-mono', c.primary && 'qs-td-text-primary', c.truncate ? 'qs-td-truncate' : (c.wrap && 'qs-td-wrap'), j === pinIndex && 'qs-td-pin'), title: text }, content);
          })));
        if (isExp) trs.push(h('tr', { key: k + '_detail', className: 'qs-tr-detail', id: detailId },
          h('td', { colSpan: nCols }, h('div', { className: 'qs-tr-detail-box', style: wrapW[0] ? { boxSizing: 'border-box', width: Math.max(160, wrapW[0] - 64) + 'px', position: 'sticky', left: '52px' } : undefined }, p.renderDetail(row)))));
      })(rows[r], r);
      if (padBottom) trs.push(h('tr', { key: '_bottom', className: 'qs-table-spacer', 'aria-hidden': 'true' }, h('td', { colSpan: nCols, style: { height: padBottom + 'px' } })));
      body = h('tbody', null, trs);
    }

    var bar = selectable && selected.length > 0 ? h('div', { className: 'qs-table-bar', role: 'status' },
      h('span', null, h('b', null, selected.length), ' selected'),
      p.selectionActions || null,
      h(Button, { variant: 'ghost', onClick: function () { setSelected([]); } }, 'Clear')) : null;

    return h('div', { className: cx('qs-table-root', p.className) }, bar,
      h('div', { ref: wrapRef, className: cx('qs-table-wrap', p.stickyFirstColumn && 'qs-table-pin'), style: p.maxHeight ? { maxHeight: p.maxHeight + 'px' } : undefined, tabIndex: p.maxHeight ? 0 : undefined, role: p.maxHeight ? 'region' : undefined, 'aria-label': p.maxHeight ? p.label : undefined },
        h('table', { id: id, style: state === 'ready' && rows.length > 0 ? { minWidth: minW + 'px' } : undefined, className: cx('qs-table', p.density === 'dense' && 'qs-table-dense', (expandable || p.onRowClick || p.rowHref) && 'qs-table-clickable'), 'aria-rowcount': p.rowCount || (virt ? rows.length : undefined), 'aria-busy': state === 'loading' ? 'true' : undefined },
          p.label ? h('caption', null, p.label) : null, colgroup, head, body)));
  }

  /* Pagination. Three modes: pages, cursor, load-more. The consumer holds the state and does the fetching. */
  function Pagination(p) {
    var mode = p.mode || 'pages', sizes = p.pageSizes || [25, 50, 100], size = p.pageSize || sizes[0];
    var total = p.total, approx = p.approximate, loaded = p.loaded || 0;
    var page = p.page || 1, pages = total != null ? Math.max(1, Math.ceil(total / size)) : null;
    var hasPrev = p.hasPrev != null ? p.hasPrev : page > 1;
    var hasNext = p.hasNext != null ? p.hasNext : (pages != null ? page < pages : true);
    var from = (page - 1) * size + 1, to = total != null ? Math.min(total, page * size) : page * size;
    var totalText = total != null ? (approx ? 'about ' + fmtNum(total) : fmtNum(total)) : null;
    var status;
    var noun = p.itemNoun || 'rows';
    if (mode === 'load-more') status = totalText ? h(F, null, 'Showing ', h('b', null, fmtNum(loaded)), ' of ' + totalText) : h(F, null, h('b', null, fmtNum(loaded)), ' ' + noun + ' loaded');
    else if (mode === 'cursor') status = p.statusText ? p.statusText
      : p.loaded != null ? (totalText ? h(F, null, h('b', null, fmtNum(p.loaded)), ' of ' + totalText + ' ' + noun) : h(F, null, h('b', null, fmtNum(p.loaded)), ' ' + noun + ' loaded'))
      : (p.pageCount != null ? h(F, null, h('b', null, fmtNum(p.pageCount)), ' ' + noun + ' on this page') : null);
    else status = totalText != null ? h(F, null, 'Showing ', h('b', null, fmtNum(from) + '–' + fmtNum(to)), ' of ' + totalText) : h(F, null, 'Showing ', h('b', null, fmtNum(from) + '–' + fmtNum(to)));
    var announce = mode === 'load-more' ? (totalText ? fmtNum(loaded) + ' of ' + totalText + ' shown' : fmtNum(loaded) + ' loaded')
      : mode === 'cursor' ? 'Page changed' + (p.statusText ? ': ' + p.statusText : p.loaded != null ? ': ' + fmtNum(p.loaded) + ' ' + noun + ' loaded' : '') + (p.newCount > 0 ? '. ' + fmtNum(p.newCount) + ' new' : '') : 'Page ' + page + (pages ? ' of ' + pages : '') + ', rows ' + from + ' to ' + to + (totalText ? ' of ' + totalText : '');

    var sizeSel = (mode !== 'load-more' && p.onPageSizeChange) ? h('label', { className: 'qs-pager-size' }, p.sizeLabel || 'Rows per page',
      h('span', { className: 'qs-pager-select-wrap' }, h('select', { className: 'qs-pager-select', value: size, onChange: function (e) { p.onPageSizeChange(Number(e.target.value)); } },
        sizes.map(function (s) { return h('option', { key: s, value: s }, s); })), h('span', { className: 'qs-pager-select-chev' }, icon('M6 9l6 6 6-6')))) : null;

    function go(n) { if (p.onPageChange) p.onPageChange(n); }
    var numbers = null;
    if (mode === 'pages' && pages != null && pages > 1) {
      var set = [1, pages, page, page - 1, page + 1].filter(function (n) { return n >= 1 && n <= pages; });
      set = set.filter(function (n, i) { return set.indexOf(n) === i; }).sort(function (a, b) { return a - b; });
      var items = [];
      set.forEach(function (n, i) {
        if (i > 0 && n - set[i - 1] > 1) items.push(h('span', { key: 'gap' + n, className: 'qs-pager-gap', 'aria-hidden': 'true' }, '…'));
        items.push(h('button', { key: n, type: 'button', className: 'qs-pager-btn', 'aria-current': n === page ? 'page' : undefined, 'aria-label': 'Page ' + n, onClick: n === page ? undefined : function () { go(n); } }, fmtNum(n)));
      });
      numbers = items;
    } else if (mode === 'pages') {
      numbers = h('span', { className: 'qs-pager-btn', 'aria-current': 'page', 'aria-label': 'Page ' + page }, 'Page ' + fmtNum(page));
    }

    var live = h('span', { className: 'qs-sr', role: 'status', 'aria-live': 'polite', 'aria-atomic': 'true' }, announce);

    if (mode === 'load-more') {
      var remaining = total != null ? Math.max(0, total - loaded) : null;
      var n = remaining != null ? Math.min(size, remaining) : size;
      return h('nav', { className: 'qs-pager-more', 'aria-label': p.label || 'More rows' },
        h('span', { className: 'qs-pager-status' }, status),
        remaining === 0 ? null : h(Button, { variant: 'secondary', onClick: p.onLoadMore, disabled: p.loading }, p.loading ? 'Loading…' : (typeof p.loadMoreLabel === 'function' ? p.loadMoreLabel(n) : p.loadMoreLabel || 'Show the next ' + fmtNum(n))), live);
    }
    return h('nav', { className: 'qs-pager', 'aria-label': p.label || 'Pagination' },
      status ? h('span', { className: 'qs-pager-status' }, status) : h('span', { className: 'qs-pager-status' }),
      sizeSel,
      mode === 'cursor' && p.newCount > 0 ? h('button', { type: 'button', className: 'qs-pager-new', onClick: p.onShowNew }, h(StatusDot, { status: 'busy' }), p.newLabel ? p.newLabel(p.newCount) : 'Show ' + fmtNum(p.newCount) + ' new ' + noun) : null,
      h('span', { className: 'qs-pager-nav' },
        h('button', { type: 'button', className: 'qs-pager-btn', disabled: !hasPrev || p.loading, onClick: function () { mode === 'cursor' ? (p.onPrev && p.onPrev()) : go(page - 1); }, 'aria-label': mode === 'cursor' ? (p.prevLabel || 'Earlier') : 'Previous page' }, TICONS.prev, mode === 'cursor' ? (p.prevLabel || 'Earlier') : null),
        numbers,
        h('button', { type: 'button', className: 'qs-pager-btn', disabled: !hasNext || p.loading, onClick: function () { mode === 'cursor' ? (p.onNext && p.onNext()) : go(page + 1); }, 'aria-label': mode === 'cursor' ? (p.nextLabel || 'Later') : 'Next page' }, mode === 'cursor' ? (p.nextLabel || 'Later') : null, TICONS.next)),
      live);
  }

  /* Select: a native select inside the same field wrapper as TextInput. */
  function Select(p) {
    var vs = useFieldValue(p), value = vs[0], set = vs[1];
    return Field(p, function (ids) {
      return h('div', { className: 'qs-select-wrap' },
        h('select', Object.assign({}, rest(p, FIELD_KEYS.concat(['options', 'placeholder'])), {
          id: ids.id, className: 'qs-input qs-select', value: value, 'data-empty': p.placeholder != null && value === '' ? 'true' : undefined,
          required: p.required || undefined, 'aria-invalid': ids.invalid ? 'true' : undefined,
          'aria-describedby': ids.described, 'aria-required': p.required ? 'true' : undefined,
          onChange: function (e) { set(e.target.value, e); }
        }),
          p.placeholder != null ? h('option', { value: '', disabled: !!p.required }, p.placeholder) : null,
          (p.options || []).map(function (o) { return typeof o === 'string' ? h('option', { key: o, value: o }, o) : h('option', { key: o.value, value: o.value, disabled: o.disabled }, o.label); })),
        h('span', { className: 'qs-select-chev' }, icon('M6 9l6 6 6-6')));
    }, value);
  }

  /* CodeBlock: event payloads, rule source, diffs. Plain mono, no highlighting; title and copy on a head row. */
  var COPY_ICON = icon('M9 9h10v10H9zM5 15V5h10');
  var CHECK_ICON = icon('M5 12l5 5L19 7');
  function CodeBlock(p) {
    var code = p.code == null ? '' : (typeof p.code === 'string' ? p.code : JSON.stringify(p.code, null, 2));
    var copied = R.useState(false);
    function copy() {
      var done = function () { copied[1](true); setTimeout(function () { copied[1](false); }, 1600); };
      if (navigator.clipboard && navigator.clipboard.writeText) navigator.clipboard.writeText(code).then(done, done);
      else { var ta = document.createElement('textarea'); ta.value = code; document.body.appendChild(ta); ta.select(); try { document.execCommand('copy'); } catch (e) {} document.body.removeChild(ta); done(); }
    }
    var lines = code.replace(/\n$/, '').split('\n'), hl = p.highlightLines || [];
    var preStyle = p.maxHeight ? { maxHeight: p.maxHeight + 'px' } : undefined;
    var body = p.lineNumbers
      ? h('pre', { tabIndex: 0, style: preStyle }, lines.map(function (ln, i) {
          var on = hl.indexOf(i + 1) >= 0;
          return h(F, { key: i }, h('span', { className: cx('qs-code-n', on && 'qs-code-n-hl'), 'aria-hidden': 'true' }, i + 1), h('span', { className: cx('qs-code-ln', on && 'qs-code-ln-hl') }, ln === '' ? ' ' : ln));
        }))
      : h('pre', { tabIndex: 0, style: preStyle }, h('code', { className: p.language ? 'language-' + p.language : undefined }, code));
    var showHead = p.title || p.copy !== false;
    return h('figure', { className: cx('qs-code', p.wrap && 'qs-code-wrap', p.lineNumbers && 'qs-code-lines', p.className), style: { margin: 0 }, 'aria-label': p.label || p.title || 'Code' },
      showHead ? h('div', { className: 'qs-code-head' },
        h('span', { className: 'qs-code-title' }, p.title || p.language || ''),
        p.copy !== false ? h(Button, { variant: 'ghost', onClick: copy, 'aria-label': copied[0] ? 'Copied' : 'Copy ' + (p.title || 'code') }, copied[0] ? CHECK_ICON : COPY_ICON, copied[0] ? 'Copied' : 'Copy') : null,
        h('span', { className: 'qs-sr', role: 'status', 'aria-live': 'polite' }, copied[0] ? 'Copied to the clipboard' : '')) : null,
      body);
  }

  /* Drawer: the right rail for record and event detail. inline sits in the page grid; overlay floats over it with a scrim. */
  function Drawer(p) {
    var ref = R.useRef(null), titleRef = R.useRef(null);
    var mode = p.mode || 'inline', open = p.open !== false;
    var id = p.id || 'qs-drawer-' + R.useId().replace(/:/g, '');
    R.useEffect(function () {
      if (!open) return;
      var prev = document.activeElement;
      if (titleRef.current && p.autoFocus !== false) titleRef.current.focus();
      function onKey(e) {
        if (e.key === 'Escape' && p.onClose) { e.stopPropagation(); p.onClose(); return; }
        if (e.key === 'Tab' && mode === 'overlay' && ref.current) {
          var f = ref.current.querySelectorAll('a[href], button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])');
          if (!f.length) return;
          var first = f[0], last = f[f.length - 1];
          if (e.shiftKey && document.activeElement === first) { e.preventDefault(); last.focus(); }
          else if (!e.shiftKey && document.activeElement === last) { e.preventDefault(); first.focus(); }
        }
      }
      var el = mode === 'overlay' ? document : ref.current;
      el.addEventListener('keydown', onKey);
      var prevOverflow = document.body.style.overflow;
      if (mode === 'overlay') document.body.style.overflow = 'hidden';
      return function () { el.removeEventListener('keydown', onKey); if (mode === 'overlay') document.body.style.overflow = prevOverflow; if (p.returnFocus !== false && prev && prev.focus) prev.focus(); };
    }, [open, mode]);
    if (!open) return null;
    var panel = h('aside', Object.assign({ ref: ref, className: cx('qs-drawer', p.className), style: p.width ? { width: p.width + 'px' } : undefined, 'aria-labelledby': id + '-t' },
      mode === 'overlay' ? { role: 'dialog', 'aria-modal': 'true' } : { role: 'complementary' }),
      h('div', { className: 'qs-drawer-head' },
        h('div', { className: 'qs-drawer-titles' },
          p.eyebrow ? h('span', { className: 'qs-drawer-eyebrow' }, p.eyebrow) : null,
          h('h2', { ref: titleRef, id: id + '-t', className: 'qs-drawer-title', tabIndex: -1, style: { margin: 0 } }, p.title)),
        (p.onPrev || p.onNext) ? h('span', { className: 'qs-drawer-nav' },
          h('button', { type: 'button', className: 'qs-drawer-close', onClick: p.onPrev, disabled: !p.onPrev, 'aria-label': p.prevLabel || 'Previous' }, icon('M15 6l-6 6 6 6')),
          h('button', { type: 'button', className: 'qs-drawer-close', onClick: p.onNext, disabled: !p.onNext, 'aria-label': p.nextLabel || 'Next' }, icon('M9 6l6 6-6 6'))) : null,
        p.onClose ? h('button', { type: 'button', className: 'qs-drawer-close', onClick: p.onClose, 'aria-label': p.closeLabel || 'Close' }, ICONS.clear) : null),
      h('div', { className: 'qs-drawer-body' }, p.children),
      p.footer ? h('div', { className: 'qs-drawer-foot' }, p.footer) : null);
    if (mode === 'overlay') return h('div', { className: 'qs-drawer-overlay', onMouseDown: function (e) { if (e.target === e.currentTarget && p.onClose) p.onClose(); } }, panel);
    return panel;
  }

  // ---- Artifacts library parts (mirrors quark app/src/ui, quark#377 to #381) ----

  // 16px outline icons on a 16 grid, stroke 1.8, currentColor. Same glyphs as the app's ui/Icon.tsx.
  var ICON_PATHS = {
    doc: 'M4.5 1.75h4.75L12 4.5v9.75H4.5zM9.25 1.75V4.5H12M6.5 7.5h3.5M6.5 10h3.5',
    page: 'M2.25 3h11.5v10H2.25zM2.25 5.75h11.5M4.25 4.4h.01M5.75 4.4h.01M5 8.25l-1.25 1.5L5 11.25M11 8.25l1.25 1.5L11 11.25',
    diagram: 'M2.5 2.5h4v3h-4zM9.5 10.5h4v3h-4zM4.5 5.5v3.5a1.5 1.5 0 0 0 1.5 1.5h3.5',
    image: 'M2.25 2.75h11.5v10.5H2.25zM2.25 11l3.5-3.5 3 3 2-2 3 3M10.5 5.75h.01',
    data: 'M2.25 2.75h11.5v10.5H2.25zM2.25 6.25h11.5M2.25 9.75h11.5M6.25 2.75v10.5',
    file: 'M4 1.75h5l3 3v9.5H4zM9 1.75v3h3',
    pin: 'M6 2h4l-.5 4 2.5 2.5H4L6.5 6zM8 8.5v5.5',
    download: 'M8 2v8.5M4.75 7.25 8 10.5l3.25-3.25M2.75 13.25h10.5',
    expand: 'M9.5 2.5h4v4M13.5 2.5 9 7M6.5 13.5h-4v-4M2.5 13.5 7 9',
    collapse: 'M13.5 2.5 9.5 6.5M9.5 3v3.5H13M2.5 13.5l4-4M6.5 13V9.5H3',
    compare: 'M5 2.5v11M11 2.5v11M2.5 5H5M11 11h2.5M2.5 8H5M11 8h2.5',
    comment: 'M2.5 3h11v7.5H7L4 13v-2.5H2.5z',
    inbox: 'M2.5 9.5 4.25 3h7.5l1.75 6.5V13h-11zM2.5 9.5h3.25l1 1.75h2.5l1-1.75h3.25',
    'side-chat': 'M1.75 2.5h8.5v6H6L3.5 10.5v-2H1.75zM12.25 5.5h2v6H12.5v2l-2.5-2H7',
    restore: 'M2.75 3v3.25H6M3.2 6A5.25 5.25 0 1 1 3 9.5',
    reveal: 'M1.75 4.25h4.5l1.25 1.5h6.75v7.5H1.75zM1.75 4.25v-1.5h4',
    link: 'M6.5 9.5l3-3M7 4.5l1-1a2.5 2.5 0 0 1 3.5 3.5l-1 1M9 11.5l-1 1a2.5 2.5 0 0 1-3.5-3.5l1-1',
    archive: 'M2 3h12v3H2zM3 6v7.25h10V6M6.5 8.75h3',
    edit: 'M10.5 2.5l3 3-8 8H2.5v-3zM9 4l3 3',
    close: 'M4 4l8 8M12 4l-8 8',
    grid: 'M2.5 2.5h4.5V7H2.5zM9 2.5h4.5V7H9zM2.5 9h4.5v4.5H2.5zM9 9h4.5v4.5H9z',
    list: 'M5.5 4h8M5.5 8h8M5.5 12h8M2.5 4h.01M2.5 8h.01M2.5 12h.01',
    plus: 'M8 3v10M3 8h10',
    search: 'M7 2.5a4.5 4.5 0 1 1 0 9 4.5 4.5 0 0 1 0-9zM10.25 10.25 13.5 13.5',
    library: 'M2.5 2.5h2.5v11H2.5zM6.5 2.5H9v11H6.5zM10.25 3.25l2.4-.65 2.85 10.6-2.4.65z',
    decision: 'M8 2a6 6 0 1 1 0 12A6 6 0 0 1 8 2zM6.3 6.3a1.8 1.8 0 1 1 2.4 1.7c-.5.2-.7.6-.7 1.1v.4M8 11.5h.01',
    worker: 'M4 5h8v7H4zM8 2v3M6 8h.01M10 8h.01M6.5 10.5h3',
    'pull-request': 'M4.5 2.5a1.5 1.5 0 1 1 0 3 1.5 1.5 0 0 1 0-3zM4.5 5.5v5M4.5 10.5a1.5 1.5 0 1 1 0 3 1.5 1.5 0 0 1 0-3zM11.5 10.5a1.5 1.5 0 1 1 0 3 1.5 1.5 0 0 1 0-3zM11.5 10.5V6a2 2 0 0 0-2-2H7.5M9 2.5L7.5 4 9 5.5',
    // Settings groups (quark: project Settings redesign)
    'id-card': 'M2.5 3.5h11v9h-11zM5 6.5h3M5 9.5h6',
    repository: 'M4 2.5h8.5v11H4a1.5 1.5 0 0 1-1.5-1.5V4A1.5 1.5 0 0 1 4 2.5zM2.5 11.5A1.5 1.5 0 0 1 4 10h8.5M6 5.5h4',
    compass: 'M13.5 8a5.5 5.5 0 1 1-11 0a5.5 5.5 0 1 1 11 0zM10.25 5.75 9 9 5.75 10.25 7 7z',
    fork: 'M2.5 8h4l3-3.5h4M6.5 8l3 3.5h4M11.5 2.5l2 2-2 2M11.5 9.5l2 2-2 2',
    'shield-check': 'M8 2l5 2v4c0 3-2.2 5-5 6c-2.8-1-5-3-5-6V4zM5.75 8l1.5 1.5 3-3',
    bell: 'M4 11V7.5a4 4 0 0 1 8 0V11l1 1.5H3zM6.5 13.5a1.5 1.5 0 0 0 3 0',
    'arrow-up': 'M8 13V3M4 7l4-4 4 4',
    'chevron-right': 'M6 3.5 10.5 8 6 12.5',
    'chevron-down': 'M3.5 6 8 10.5 12.5 6',
    check: 'M3 8.5l3 3 7-7',
    'arrow-down': 'M8 3v10M4 9l4 4 4-4',
    // Status bar: the cloud data plane (quark: status bar rework)
    cloud: 'M4.75 12.5a3 3 0 0 1-.4-5.97A4 4 0 0 1 12 6.1a3.2 3.2 0 0 1-.25 6.4z',
    // Instance admin: the Quark Cloud Platform scope and its Overview
    server: 'M2.5 2.5h11v4.5h-11zM2.5 9h11v4.5h-11zM5 4.75h.01M5 11.25h.01',
    pulse: 'M1.75 8h3l1.75-4 3 8 1.75-4h3',
    home: 'M2.5 7.5 8 2.75l5.5 4.75v6H10v-4H6v4H2.5z',
    people: 'M6 7.5a2.25 2.25 0 1 0 0-4.5 2.25 2.25 0 0 0 0 4.5zM1.75 13c.3-2.1 2-3.25 4.25-3.25s3.95 1.15 4.25 3.25M10.75 7.25a1.9 1.9 0 0 0 0-3.8M12.25 9.9c1.2.4 1.85 1.4 2 3.1',
    usage: 'M3 13.25V8.5M8 13.25V2.75M13 13.25V6',
    settings: 'M2.5 4.5h6M11.5 4.5h2M10 3v3M2.5 11.5h2M7.5 11.5h6M6 10v3',
    open: 'M9.5 2.5h4v4M13.5 2.5 8 8M11.5 9.5v4h-9v-9h4',
    lock: 'M4 7.25h8v6.25H4zM5.75 7.25V5.5a2.25 2.25 0 0 1 4.5 0v1.75',
    more: 'M3.5 8h.01M8 8h.01M12.5 8h.01',
    computer: 'M2 3h12v7.5H2zM6 13.5h4M8 10.5v3',
    window: 'M2 3h12v10H2zM2 5.75h12M3.75 4.4h.01M5.25 4.4h.01'
  };
  var ICON_NAMES = Object.keys(ICON_PATHS);
  function Icon(p) {
    var size = p.size || 16;
    return h('svg', { viewBox: '0 0 16 16', width: size, height: size, className: cx('qs-icon', p.className), role: p.label ? 'img' : undefined,
      'aria-label': p.label, 'aria-hidden': p.label ? undefined : 'true', focusable: 'false' },
      h('path', { d: ICON_PATHS[p.name] || ICON_PATHS.file, fill: 'none', stroke: 'currentColor', strokeWidth: 1.8, strokeLinecap: 'round', strokeLinejoin: 'round', vectorEffect: 'non-scaling-stroke' }));
  }

  function IconButton(p) {
    var variant = p.variant || 'ghost';
    return h('button', Object.assign({ type: 'button' }, rest(p, ['variant', 'label', 'icon', 'className', 'children']), {
      'aria-label': p.label, title: p.title || p.label, className: cx('qs-btn', 'qs-btn-' + variant, 'qs-icon-btn', p.className)
    }), p.icon ? h(Icon, { name: p.icon }) : p.children);
  }

  function SegmentedControl(p) {
    var st = window.React.useState(p.defaultValue != null ? p.defaultValue : (p.segments[0] && p.segments[0].value));
    var value = p.value != null ? p.value : st[0];
    var refs = window.React.useRef([]);
    function pick(v) { if (p.value == null) st[1](v); if (p.onChange) p.onChange(v); }
    function onKey(e, i) {
      var n = p.segments.length, j = e.key === 'ArrowRight' || e.key === 'ArrowDown' ? (i + 1) % n : e.key === 'ArrowLeft' || e.key === 'ArrowUp' ? (i - 1 + n) % n : -1;
      if (j < 0) return; e.preventDefault(); pick(p.segments[j].value); if (refs.current[j]) refs.current[j].focus();
    }
    return h('div', { role: 'radiogroup', 'aria-label': p.label, className: cx('qs-seg', p.className) },
      p.segments.map(function (s, i) {
        var on = s.value === value;
        return h('button', { key: s.value, type: 'button', role: 'radio', 'aria-checked': on ? 'true' : 'false', tabIndex: on ? 0 : -1,
          ref: function (el) { refs.current[i] = el; }, 'aria-label': s.label, title: s.label, className: 'qs-seg-item',
          onClick: function () { pick(s.value); }, onKeyDown: function (e) { onKey(e, i); } },
          s.icon ? h(Icon, { name: s.icon }) : null, s.iconOnly ? null : s.label);
      }));
  }

  var KIND_LABEL = { doc: 'Document', page: 'Page', diagram: 'Diagram', image: 'Image', data: 'Data', file: 'File' };
  function KindMark(p) {
    var kind = KIND_LABEL[p.kind] ? p.kind : 'file', size = p.size || 28;
    return h('span', { className: 'qs-kind qs-kind-' + kind, style: { width: size + 'px', height: size + 'px' }, 'aria-hidden': 'true' },
      h(Icon, { name: kind, size: Math.round(size * 0.57) }));
  }

  function ArtifactCard(p) {
    var kind = KIND_LABEL[p.kind] ? p.kind : 'file';
    return h('a', { href: p.href || '#', className: cx('qs-artifact', p.archived && 'qs-artifact-archived', p.className), 'data-kind': kind, onClick: p.onOpen ? function (e) { e.preventDefault(); p.onOpen(); } : undefined },
      h('span', { className: 'qs-artifact-head' },
        h(KindMark, { kind: kind }),
        h('span', { className: 'qs-artifact-type' }, KIND_LABEL[kind]),
        h('span', { className: 'qs-artifact-version' }, 'v' + p.version),
        p.pinned ? h('span', { className: 'qs-artifact-pin' }, h(Icon, { name: 'pin', size: 12, label: 'Pinned' })) : null),
      h('span', { className: 'qs-artifact-title' }, p.title),
      p.summary ? h('span', { className: 'qs-artifact-summary' }, p.summary) : null,
      h('span', { className: 'qs-artifact-foot' },
        h('span', { className: 'qs-artifact-maker' }, p.project ? h(F, null, h('span', null, p.project), h('span', { 'aria-hidden': 'true' }, ' · ')) : null, p.maker),
        h('span', null, p.archived ? 'Archived' : p.updated)));
  }

  var REF_LABEL = { decision: 'Decision', worker: 'Worker', 'pull-request': 'Pull request', artifact: 'Artifact', issue: 'Issue', 'side-chat': 'Side chat' };
  var REF_ICON = { decision: 'decision', worker: 'worker', 'pull-request': 'pull-request', artifact: 'doc', issue: 'list', 'side-chat': 'side-chat' };
  function ObjectRef(p) {
    var kind = REF_LABEL[p.kind] ? p.kind : 'artifact';
    return h('div', { className: cx('qs-ref', 'qs-ref-' + kind, p.className) },
      h('a', { href: p.href || '#', className: 'qs-ref-main' },
        h('span', { className: 'qs-ref-mark', 'aria-hidden': 'true' }, h(Icon, { name: REF_ICON[kind] })),
        h('span', { className: 'qs-ref-body' },
          h('span', { className: 'qs-ref-meta' },
            h('span', { className: 'qs-ref-kind' }, REF_LABEL[kind]),
            p.tag ? h('span', { className: 'qs-ref-tag' }, p.tag) : null,
            p.status ? h('span', { className: 'qs-ref-status' }, h('span', { className: 'qs-dot qs-dot-' + (p.status.tone || 'idle'), 'aria-hidden': 'true' }), p.status.label) : null),
          h('span', { className: 'qs-ref-title' }, p.title),
          p.summary ? h('span', { className: 'qs-ref-summary' }, p.summary) : null)),
      p.actions ? h('span', { className: 'qs-ref-actions' }, p.actions) : null);
  }

  function Tabs(p) {
    var st = window.React.useState(p.defaultValue != null ? p.defaultValue : (p.tabs[0] && p.tabs[0].value));
    var value = p.value != null ? p.value : st[0];
    var refs = window.React.useRef([]);
    function pick(v) { if (p.value == null) st[1](v); if (p.onChange) p.onChange(v); }
    function onKey(e, i) {
      var n = p.tabs.length, j = e.key === 'ArrowRight' ? (i + 1) % n : e.key === 'ArrowLeft' ? (i - 1 + n) % n : e.key === 'Home' ? 0 : e.key === 'End' ? n - 1 : -1;
      if (j < 0) { if ((e.key === 'Delete' || e.key === 'Backspace') && p.tabs[i].closable && p.onClose) { e.preventDefault(); p.onClose(p.tabs[i].value); } return; }
      e.preventDefault(); pick(p.tabs[j].value); if (refs.current[j]) refs.current[j].focus();
    }
    return h('div', { role: 'tablist', 'aria-label': p.label, className: cx('qs-tabs', 'qs-tabs-' + (p.variant || 'pill'), p.className) },
      p.tabs.map(function (t, i) {
        var on = t.value === value;
        return h('span', { key: t.value, className: cx('qs-tab', on && 'qs-tab-on', t.closable && 'qs-tab-closable') },
          h('button', { type: 'button', role: 'tab', 'aria-selected': on ? 'true' : 'false', tabIndex: on ? 0 : -1, ref: function (el) { refs.current[i] = el; },
            className: 'qs-tab-btn', onClick: function () { pick(t.value); }, onKeyDown: function (e) { onKey(e, i); } },
            t.icon ? h(Icon, { name: t.icon, size: 14 }) : null,
            h('span', { className: 'qs-tab-label' }, t.label),
            t.count != null ? h('span', { className: 'qs-tab-count' }, t.count) : null),
          t.closable ? h('button', { type: 'button', className: 'qs-tab-close', 'aria-label': 'Close ' + t.label, tabIndex: -1,
            onClick: function () { if (p.onClose) p.onClose(t.value); } }, h(Icon, { name: 'close', size: 12 })) : null);
      }));
  }

  function Prose(p) {
    return h('div', { className: cx('qs-prose', p.className) }, p.children);
  }

  // Comment threads (live threads, design D): the margin beside an artifact. Each thread is a side
  // chat anchored to quoted words or a pinned element; Quark answers at once and edits the spot as
  // a new version. Cards sit level with their spots. Mirrors the app's components/artifacts/
  // CommentMargin.tsx; states are StatePills (Working = busy, Queued, Done · vN, Needs you, Failed).
  var THREAD_PILL = { 'new': null, working: ['busy', 'Working'], queued: ['queued', 'Queued'], done: ['done', 'Done'],
    needs_you: ['needs', 'Needs you'], failed: ['failed', 'Failed'], resolved: ['done', 'Resolved'] };
  function CommentPin(p) {
    return h('span', { className: cx('qs-pin', p.done && 'qs-pin-done', p.className), 'aria-label': 'Thread ' + p.n }, p.n);
  }
  function ThreadCard(p) {
    var st = p.state || 'done', pill = THREAD_PILL[st];
    var label = pill ? (st === 'done' && p.version ? 'Done · v' + p.version : st === 'done' && !p.version ? 'Answered' : pill[1]) : null;
    if (st === 'resolved') {
      return h('div', { className: cx('qs-thread-folded', p.className) }, h(CommentPin, { n: p.n, done: true }),
        h('span', { className: 'qs-thread-folded-text' }, p.title), p.version ? h('span', { className: 'qs-thread-meta' }, 'kept in v' + p.version) : null,
        p.actions || null);
    }
    return h('article', { className: cx('qs-thread', p.selected && 'qs-thread-selected', st === 'new' && 'qs-thread-new', (st === 'working' || st === 'queued') && 'qs-thread-running', p.className) },
      h('header', { className: 'qs-thread-head' }, p.n != null ? h(CommentPin, { n: p.n }) : null,
        h('span', { className: 'qs-thread-kind' }, p.kind || 'Words'),
        label ? h(StatePill, { state: pill[0], label: label }) : null),
      p.quote ? h('blockquote', { className: 'qs-comment-quote' }, p.quote) : null,
      (p.messages || []).map(function (m, i) {
        return m.who === 'You'
          ? h('div', { key: i, className: 'qs-thread-said' }, h('span', { className: 'qs-thread-who' }, 'You'), h('p', null, m.text))
          : h(CitedAnswer, { key: i, author: m.who || 'Quark', sources: m.sources }, m.text);
      }),
      p.status ? h('ol', { className: 'qs-thread-trail' }, h(StepRow, { state: 'done', title: p.status })) : null,
      st === 'working' || st === 'queued' ? h('div', { className: 'qs-thread-running-line' },
        h('span', null, st === 'queued' ? 'Waits for another thread rewriting this spot.' : (p.working || 'Working on it…')), p.stop || null) : null,
      p.field || null,
      p.actions ? h('div', { className: 'qs-comment-actions' }, p.actions) : null);
  }
  function CommentThread(p) {
    return h('aside', { className: cx('qs-margin', p.className), 'aria-label': p.label || 'Comment threads' },
      h('div', { className: 'qs-margin-head' }, h('span', null, 'Open ' + (p.open || 0)), h('span', { className: 'qs-thread-meta' }, 'Resolved ' + (p.resolved || 0)),
        p.headActions ? h('span', { className: 'qs-margin-head-actions' }, p.headActions) : null),
      h('div', { className: 'qs-margin-cards' }, p.children || h('p', { className: 'qs-comments-empty' },
        p.emptyText || 'Select words or press Comment and pick an element. Quark answers each comment at once and makes the change in place.')),
      p.folded ? h('div', { className: 'qs-margin-folded' }, p.folded) : null);
  }


  // Activity log: moments in time order on a rail of dots. Lane 0 is the coordinator and the
  // people; each worker gets a lane that forks where it started and merges where it finished.
  // Mirrors the app's ui/ActivityLog.tsx and ui/activityRail.ts.
  var WORKER_LANES = 3;
  function railFor(rows) {
    var n = rows.length, last = {}, active = [], lanes = 1;
    rows.forEach(function (r, i) { if (r.worker) last[r.worker] = i; if (r.starts && last[r.starts] == null) last[r.starts] = i; });
    function laneOf(w) { for (var k = 0; k < active.length; k++) if (active[k][0] === w) return active[k][1]; return null; }
    function take() { for (var l = 1; l <= WORKER_LANES; l++) { if (!active.some(function (a) { return a[1] === l; })) return l; } return WORKER_LANES; }
    var out = rows.map(function (r, i) {
      var segs = [{ lane: 0, from: i > 0 ? 'top' : 'dot', to: i < n - 1 ? 'bottom' : 'dot' }], lane = 0, link = null;
      var ending = r.worker && r.ends ? r.worker : null;
      active.forEach(function (a) { if (a[0] !== r.worker) segs.push({ lane: a[1], from: 'top', to: 'bottom' }); });
      if (r.starts && laneOf(r.starts) == null) {
        var l = take(); active.push([r.starts, l]); link = { lane: l, kind: 'fork' };
        if ((last[r.starts] != null ? last[r.starts] : i) > i) segs.push({ lane: l, from: 'dot', to: 'bottom' });
      } else if (r.worker) {
        var had = laneOf(r.worker); lane = had != null ? had : take();
        if (had == null) active.push([r.worker, lane]);
        var done = ending === r.worker;
        segs.push({ lane: lane, from: 'top', to: done ? 'dot' : 'bottom' });
        if (done) link = { lane: lane, kind: 'merge' };
      }
      if (ending) active = active.filter(function (a) { return a[0] !== ending; });
      segs.forEach(function (sg) { lanes = Math.max(lanes, sg.lane + 1); });
      if (link) lanes = Math.max(lanes, link.lane + 1);
      return { lane: lane, segs: segs, link: link };
    });
    return { rows: out, lanes: lanes };
  }

  var ACT_LANE = 10, ACT_DOT = 9, ACT_TOP = 9;
  function actTime(at) {
    var d = new Date(at);
    return isNaN(d.getTime()) ? '' : d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
  }
  function ActivityRail(p) {
    var row = p.row, mid = ACT_TOP + ACT_DOT / 2;
    function x(l) { return 6 + l * ACT_LANE; }
    return h('div', { className: 'qs-act-rail', style: { width: (12 + (p.lanes - 1) * ACT_LANE + 8) + 'px' }, 'aria-hidden': 'true' },
      row.segs.map(function (sg, i) {
        var st = { left: x(sg.lane) + 'px', top: (sg.from === 'top' ? 0 : mid) + 'px' };
        if (sg.to === 'bottom') st.bottom = 0; else st.height = (sg.from === 'top' ? mid : 0) + 'px';
        return h('span', { key: i, className: cx('qs-act-line', sg.lane > 0 && 'qs-act-line-worker'), style: st });
      }),
      row.link ? h('span', { className: 'qs-act-link', style: { left: x(0) + 'px', top: mid + 'px', width: (x(row.link.lane) - x(0)) + 'px' } }) : null,
      h('span', { className: 'qs-act-dot qs-act-dot-' + p.dot, style: { left: (x(row.lane) - (ACT_DOT - 1) / 2) + 'px', top: ACT_TOP + 'px' } }));
  }
  function ActivityMoment(p) {
    var it = p.item, st = window.React.useState(false), open = st[0];
    var row = it.rail || { lane: 0, segs: [{ lane: 0, from: 'top', to: 'bottom' }] };
    return h('li', { className: cx('qs-act-moment', it.dot === 'running' && 'qs-act-running'), 'data-dot': it.dot },
      h('time', { className: 'qs-act-time', dateTime: it.at, title: it.at }, actTime(it.at)),
      h(ActivityRail, { row: row, lanes: p.lanes, dot: it.dot }),
      h('div', { className: 'qs-act-body' },
        h('div', { className: 'qs-act-head' }, it.who,
          it.kind ? h('span', { className: 'qs-act-kind' }, it.kind) : null,
          it.badge ? h('span', { className: 'qs-act-badge qs-act-badge-' + it.badge.tone }, it.badge.label) : null),
        h('div', { className: 'qs-act-text' }, it.text),
        it.detail ? (open
          ? h('div', { className: 'qs-act-detail' }, it.detail, ' ', h('button', { type: 'button', className: 'qs-act-more', onClick: function () { st[1](false); } }, 'Less'))
          : h('button', { type: 'button', className: 'qs-act-more', 'aria-expanded': 'false', onClick: function () { st[1](true); } }, 'More')) : null,
        it.chips ? h('div', { className: 'qs-act-chips' }, it.chips) : null,
        it.card ? h('div', { className: 'qs-act-card' }, it.card) : null));
  }
  function ActivityLog(p) {
    var items = p.items || [], R = window.React, box = R.useRef(null), atEnd = R.useRef(true);
    var lastKey = items.length ? items[items.length - 1].key : null, follow = p.follow !== false;
    R.useLayoutEffect(function () { var el = box.current; if (el && follow && atEnd.current) el.scrollTop = el.scrollHeight; }, [lastKey, follow]);
    R.useEffect(function () {
      var el = box.current; if (!el) return undefined;
      function onScroll() { atEnd.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40; }
      el.addEventListener('scroll', onScroll, { passive: true });
      return function () { el.removeEventListener('scroll', onScroll); };
    }, []);
    return h('div', { ref: box, className: cx('qs-act-log', p.className), tabIndex: 0, 'aria-label': p.label || 'Activity', style: p.height ? { maxHeight: p.height + 'px' } : undefined },
      p.before,
      items.length === 0 ? h('p', { className: 'qs-act-empty' }, p.empty || 'Nothing happened yet.') :
        h('ol', { className: 'qs-act-list' }, items.map(function (it) {
          return h(F, { key: it.key },
            it.group ? h('li', { className: 'qs-act-group qs-label', 'aria-hidden': 'true' }, it.group) : null,
            h(ActivityMoment, { item: it, lanes: p.lanes || 1 }));
        })));
  }
  function ActivityChip(p) {
    var cls = cx('qs-act-chip', p.href && 'qs-act-chip-link', p.className);
    return p.href ? h('a', { className: cls, href: p.href, title: p.title }, p.children) : h('span', { className: cls, title: p.title }, p.children);
  }

  // ---- Settings parts (mirrors quark app/src/ui: SearchBox, SectionNav, SettingRow) ----

  /** `text` with the first match of `query` marked (case ignored). */
  function Highlight(p) {
    var q = (p.query || '').trim().toLowerCase();
    var i = q ? p.text.toLowerCase().indexOf(q) : -1;
    if (i < 0) return h(F, null, p.text);
    return h(F, null, p.text.slice(0, i), h('mark', { className: 'qs-hl' }, p.text.slice(i, i + q.length)), p.text.slice(i + q.length));
  }

  var searchSeq = 0;
  /** A search box with suggestions to jump to: an ARIA combobox. Arrows move, Enter picks, Escape closes then clears. */
  function SearchBox(p) {
    var st = window.React.useState(false), open = st[0], setOpen = st[1];
    var ac = window.React.useState(0), active = ac[0], setActive = ac[1];
    var idRef = window.React.useRef(null);
    if (!idRef.current) idRef.current = 'qs-sb-' + (++searchSeq);
    var list = idRef.current, sugg = p.suggestions || [], shown = open && sugg.length > 0;
    var at = Math.min(active, sugg.length - 1);
    function pick(id) { setOpen(false); if (p.onPick) p.onPick(id); }
    function onKeyDown(e) {
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault(); setOpen(true);
        if (sugg.length) setActive((at + (e.key === 'ArrowDown' ? 1 : sugg.length - 1)) % sugg.length);
      } else if (e.key === 'Enter') { if (shown && sugg[at]) { e.preventDefault(); pick(sugg[at].id); } }
      else if (e.key === 'Escape') { if (shown) { e.preventDefault(); setOpen(false); } else if (p.value) { e.preventDefault(); p.onChange(''); } }
    }
    return h('div', { className: cx('qs-search', p.className) },
      h('span', { className: 'qs-search-icon' }, h(Icon, { name: 'search', size: 14 })),
      h('input', { type: 'search', role: 'combobox', className: 'qs-search-input', 'aria-label': p.label, 'aria-expanded': shown,
        'aria-controls': list, 'aria-autocomplete': 'list', 'aria-activedescendant': shown ? list + '-' + at : undefined,
        value: p.value, placeholder: p.placeholder, onKeyDown: onKeyDown,
        onChange: function (e) { p.onChange(e.target.value); setActive(0); setOpen(true); },
        onFocus: function () { setOpen(true); }, onBlur: function () { setOpen(false); } }),
      p.value ? h('button', { type: 'button', className: 'qs-search-clear', 'aria-label': 'Clear ' + String(p.label).toLowerCase(), title: 'Clear',
        onMouseDown: function (e) { e.preventDefault(); }, onClick: function () { p.onChange(''); } }, h(Icon, { name: 'close', size: 12 })) : null,
      h('div', { id: list, role: 'listbox', 'aria-label': p.suggestionsLabel || 'Suggestions', className: 'qs-search-list', hidden: !shown },
        p.suggestionsLabel ? h('div', { className: 'qs-search-head' }, p.suggestionsLabel) : null,
        sugg.map(function (s, i) {
          return h('div', { key: s.id, id: list + '-' + i, role: 'option', 'aria-selected': i === at, className: 'qs-search-opt',
            onMouseDown: function (e) { e.preventDefault(); pick(s.id); }, onMouseEnter: function () { setActive(i); } },
            s.kind ? h('span', { className: 'qs-search-kind' }, s.kind) : null,
            h('span', { className: 'qs-search-text' }, h('span', { className: 'qs-search-label' }, s.label), s.detail ? h('span', { className: 'qs-search-detail' }, s.detail) : null));
        }),
        h('div', { className: 'qs-search-keys' }, '↑↓ move · ↵ jump · Esc close')));
  }

  /** A page's sections down its left side: icon, name, optional count and a changed dot. Each is a link. */
  function SectionNav(p) {
    return h('nav', { className: cx('qs-secnav', p.className), 'aria-label': p.label },
      (p.items || []).map(function (it) {
        var on = it.id === p.current;
        return h('a', { key: it.id, href: it.href || '#', className: 'qs-secnav-item', 'aria-current': on ? 'page' : undefined,
          onClick: function (e) { if (p.onPick) { if (!it.href) e.preventDefault(); p.onPick(it.id); } } },
          h('span', { className: 'qs-secnav-icon' }, h(Icon, { name: it.icon })),
          h('span', { className: 'qs-secnav-label' }, it.label),
          it.marked ? h('span', { className: 'qs-secnav-dot', role: 'img', 'aria-label': it.markLabel || 'Changed' }) : null,
          it.count != null ? h('span', { className: 'qs-secnav-count' }, it.count) : null);
      }));
  }

  /** One group of settings: an icon, its name and the question it answers, its rows in one box. */
  function SettingGroup(p) {
    return h('section', { className: cx('qs-setgroup', p.className), id: p.id, 'aria-label': typeof p.title === 'string' ? p.title : undefined },
      h('div', { className: 'qs-setgroup-head' },
        p.icon ? h('span', { className: 'qs-setgroup-icon' }, h(Icon, { name: p.icon })) : null,
        h('h2', { className: 'qs-setgroup-title' }, p.title),
        p.question ? h('span', { className: 'qs-setgroup-q' }, p.question) : null),
      h('div', { className: 'qs-setgroup-box' }, p.children));
  }

  /** One setting: what it does, a help line, tags, its control on the right and anything wider under it. */
  function SettingRow(p) {
    return h('div', { className: cx('qs-setrow', p.focused && 'qs-setrow-focused', p.className), id: p.id },
      h('div', { className: 'qs-setrow-top' },
        h('div', { className: 'qs-setrow-text' },
          h('span', { className: 'qs-setrow-title' }, h(Highlight, { text: p.title, query: p.query })),
          p.help ? h('span', { className: 'qs-setrow-help' }, p.help) : null,
          p.tags ? h('span', { className: 'qs-setrow-tags' }, p.tags) : null),
        p.control ? h('div', { className: 'qs-setrow-control' }, p.control) : null),
      p.children ? h('div', { className: 'qs-setrow-body' }, p.children) : null);
  }

  // Side chats: a second conversation with the coordinator that never enters the main one.
  // StatePill, CitedAnswer + Cite, SuggestionCard, BriefCard, QueuedNote, StepRow + Trail,
  // ChatRow and DiscussButton. Mirrors the app's ui/ parts of the same names.
  var STATE_WORD = { busy: 'Busy', needs: 'Needs you', warn: 'Warning', done: 'Done', queued: 'Queued', failed: 'Failed', idle: 'Idle' };
  function StateShape(p) {
    var st = STATE_WORD[p.state] ? p.state : 'idle';
    return h('span', { className: 'qs-shape qs-shape-' + st, 'aria-hidden': 'true' });
  }
  function StatePill(p) {
    var st = STATE_WORD[p.state] ? p.state : 'idle';
    return h('span', { className: cx('qs-state', 'qs-state-' + st, p.className) }, h(StateShape, { state: st }), p.label || STATE_WORD[st]);
  }


  // QuarkLoader: the one loading screen. The Quark mark's outline traces itself while three quarks orbit it,
  // under a title and a line that changes every 2.6s (the last line stays). In the app: ui/QuarkLoader.tsx;
  // the Cluster gateway's waking page draws the same art.
  var QL_FRAME = 'M60 12 H36 Q12 12 12 36 V64 Q12 88 36 88 H64 Q88 88 88 64 V40';
  var WAKING_LINES = ['Gathering your quarks…', 'Binding the gluons…', 'Restoring your projects…', 'Waking the coordinators…', 'Warming up the agents…', 'Almost there…'];
  function QuarkLoader(p) {
    var R = window.React, lines = p.lines || [], st = R.useState(0), i = st[0], setI = st[1];
    R.useEffect(function () {
      if (lines.length < 2) return;
      var t = setInterval(function () { setI(function (n) { return Math.min(n + 1, lines.length - 1); }); }, 2600);
      return function () { clearInterval(t); };
    }, [lines.length]);
    return h('div', { className: cx('qs-loader', p.compact && 'qs-loader-compact', p.overlay && 'qs-loader-overlay', p.className), role: 'status' },
      h('div', { className: 'qs-loader-stage', 'aria-hidden': 'true' },
        h('div', { className: 'qs-loader-orbit' }, h('span', { className: 'qs-loader-q qs-loader-q-r' })),
        h('div', { className: 'qs-loader-orbit qs-loader-orbit-b' }, h('span', { className: 'qs-loader-q qs-loader-q-g' })),
        h('div', { className: 'qs-loader-orbit qs-loader-orbit-c' }, h('span', { className: 'qs-loader-q qs-loader-q-b' })),
        h('svg', { className: 'qs-loader-mark', viewBox: '0 0 100 100' },
          h('path', { className: 'qs-loader-base', d: QL_FRAME }),
          h('path', { className: 'qs-loader-frame', pathLength: 100, d: QL_FRAME }),
          h('circle', { className: 'qs-loader-dot', cx: 40, cy: 60, r: 11 }),
          h('circle', { className: 'qs-loader-dot qs-loader-dot-two', cx: 80, cy: 20, r: 13 }))),
      h('div', { className: 'qs-loader-title' }, p.title),
      lines.length ? h('div', { className: 'qs-loader-line', key: i }, lines[Math.min(i, lines.length - 1)]) : null,
      p.compact ? null : h('div', { className: 'qs-loader-bar' }, h('i', null)),
      p.note ? h('div', { className: 'qs-loader-note' }, p.note) : null);
  }

  function Cite(p) {
    return h('a', { href: p.href || '#', className: 'qs-cite', 'aria-label': 'Source ' + p.n }, p.n);
  }
  function CitedAnswer(p) {
    var sources = p.sources || [];
    return h('div', { className: cx('qs-answer', p.className) },
      p.author ? h('div', { className: 'qs-answer-who' }, h('span', { className: 'qs-answer-author' }, p.author), p.when ? h('span', null, p.when) : null) : null,
      p.trail ? h('div', { className: 'qs-answer-trail' }, p.trail) : null,
      sources.length ? h('ol', { className: 'qs-sources', 'aria-label': 'Sources' }, sources.map(function (s, i) {
        return h('li', { key: i }, h('a', { href: s.href || '#', className: 'qs-source' },
          h('span', { className: 'qs-cite', 'aria-hidden': 'true' }, s.n || i + 1),
          h('span', { className: 'qs-source-title' }, s.title),
          s.meta ? h('span', { className: 'qs-source-meta' }, s.meta) : null));
      })) : null,
      h('div', { className: 'qs-answer-body' }, p.children),
      p.after || null,
      p.followUps && p.followUps.length ? h('div', { className: 'qs-followups' }, p.followUps.map(function (f, i) {
        return h('button', { key: i, type: 'button', className: 'qs-followup', onClick: p.onFollowUp ? function () { p.onFollowUp(f); } : undefined }, f);
      })) : null);
  }

  function SuggestionCard(p) {
    return h('div', { className: cx('qs-suggest', p.className) },
      h('span', { className: 'qs-suggest-label' }, p.label || 'Suggested'),
      h('div', { className: 'qs-suggest-body' }, p.children),
      p.actions ? h('div', { className: 'qs-suggest-actions' }, p.actions) : null);
  }

  var INTENTS = [
    { value: 'do', label: 'Do this' }, { value: 'context', label: 'For context' },
    { value: 'remember', label: 'Remember' }, { value: 'decide', label: 'Needs a decision' }];
  var INTENT_WORD = { do: 'Do this', context: 'For context', remember: 'Remember', decide: 'Needs a decision' };
  function BriefField(p) {
    return h('div', { className: 'qs-brief-field' }, h('span', { className: 'qs-brief-label' }, p.label), h('div', { className: 'qs-brief-value' }, p.children));
  }
  function BriefCard(p) {
    var intent = INTENT_WORD[p.intent] ? p.intent : 'do';
    var because = p.because || [], sources = p.sources || [];
    var list = because.length ? h('ul', { className: 'qs-brief-list' }, because.map(function (b, i) { return h('li', { key: i }, b); })) : null;
    var src = sources.length ? h('span', { className: 'qs-brief-sources' }, sources.map(function (s, i) {
      return h('span', { key: i, className: 'qs-source qs-source-sm' }, h('span', { className: 'qs-cite', 'aria-hidden': 'true' }, s.n || i + 1), h('span', { className: 'qs-source-title' }, s.title));
    })) : null;
    if (p.pending) {
      return h('section', { className: cx('qs-brief', 'qs-brief-draft', p.className), 'aria-label': p.heading || 'Brief for the coordinator', 'aria-busy': 'true' },
        h('div', { className: 'qs-brief-head' }, h('strong', null, p.heading || 'Brief for the coordinator'), h('span', { style: { marginLeft: 'auto' } }, h(StatePill, { state: 'busy', label: 'Drafting' }))),
        h('span', { className: 'qs-brief-note' }, p.note || 'Writing the brief from this chat. You edit it before it goes.'));
    }
    if (p.draft) {
      return h('section', { className: cx('qs-brief', 'qs-brief-draft', p.className), 'aria-label': 'Brief for the coordinator' },
        h('div', { className: 'qs-brief-head' }, h('strong', null, p.heading || 'Brief for the coordinator'), h('span', { className: 'qs-brief-note' }, p.note || 'Drafted from this chat. Edit before sending.')),
        h(BriefField, { label: 'Ask' }, p.ask),
        list || p.becauseField ? h(BriefField, { label: 'Because' }, p.becauseField || list) : null,
        p.open ? h(BriefField, { label: 'Still open' }, p.open) : null,
        src ? h(BriefField, { label: 'Sources' }, src) : null,
        h('div', { className: 'qs-brief-foot' }, p.footnote ? h('span', { className: 'qs-brief-note' }, p.footnote) : null, h('span', { className: 'qs-brief-actions' }, p.actions)));
    }
    return h('section', { className: cx('qs-brief', p.className), 'aria-label': 'Brief from a side chat' },
      h('div', { className: 'qs-brief-meta' },
        h(Icon, { name: 'side-chat', size: 14 }),
        h('span', { className: 'qs-brief-from' }, p.from || 'Side chat'),
        h('span', { className: 'qs-brief-intent' }, INTENT_WORD[intent]),
        p.state ? h(StatePill, p.state) : null),
      h('p', { className: 'qs-brief-ask' }, p.ask),
      list, p.open ? h('p', { className: 'qs-brief-open' }, 'Still open: ', p.open) : null,
      src, p.actions ? h('div', { className: 'qs-brief-actions' }, p.actions) : null);
  }

  function QueuedNote(p) {
    var st = p.state || 'queued';
    return h('div', { className: cx('qs-queued', 'qs-queued-' + st, p.className) },
      h('div', { className: 'qs-queued-body' }, p.children),
      h('div', { className: 'qs-queued-foot' },
        h(StatePill, { state: st === 'delivered' ? 'done' : st === 'failed' ? 'failed' : 'queued', label: st === 'delivered' ? 'Delivered' : st === 'failed' ? 'Not delivered' : st === 'sending' ? 'Sending' : 'Queued' }),
        p.note ? h('span', { className: 'qs-queued-note' }, p.note) : null,
        st === 'queued' || st === 'failed' ? h('span', { className: 'qs-queued-actions' },
          p.onSendNow ? h(Button, { variant: 'ghost', onClick: p.onSendNow }, st === 'failed' ? 'Retry' : 'Send now') : null,
          p.onEdit ? h(Button, { variant: 'ghost', onClick: p.onEdit }, 'Edit') : null,
          p.onCancel ? h(Button, { variant: 'ghost', onClick: p.onCancel }, 'Cancel') : null) : null));
  }

  function StepRow(p) {
    return h('li', { className: cx('qs-step', p.className) },
      h(StateShape, { state: p.state }),
      h('span', { className: 'qs-step-text' }, h('span', { className: 'qs-step-title' }, p.title), p.detail ? h('span', { className: 'qs-step-detail' }, p.detail) : null),
      p.when ? h('span', { className: 'qs-step-when' }, p.when) : null,
      h('span', { className: 'qs-sr' }, STATE_WORD[p.state] || ''));
  }
  function Trail(p) {
    return h('section', { className: cx('qs-trail', p.className), 'aria-label': p.label || 'Trail' },
      p.label ? h('span', { className: 'qs-trail-label' }, p.label) : null,
      h('ol', { className: 'qs-trail-list' }, (p.steps || []).map(function (s, i) { return h(StepRow, Object.assign({ key: i }, s)); })));
  }

  var CHAT_KIND = { decision: ['decision', 'D'], issue: ['issue', 'I'], 'pull-request': ['pull-request', 'PR'], worker: ['worker', 'W'], artifact: ['artifact', 'A'] };
  function ChatRow(p) {
    var k = p.anchor && CHAT_KIND[p.anchor] ? p.anchor : null;
    return h('a', { href: p.href || '#', className: cx('qs-chatrow', p.selected && 'qs-chatrow-on', p.className), 'aria-current': p.selected ? 'true' : undefined },
      h('span', { className: cx('qs-chatrow-mark', 'qs-chatrow-' + (k || 'standalone')), 'aria-hidden': 'true' },
        k ? h(Icon, { name: k === 'artifact' ? 'doc' : k === 'issue' ? 'list' : REF_ICON[k] || 'side-chat', size: 14 }) : h(Icon, { name: 'side-chat', size: 14 })),
      h('span', { className: 'qs-chatrow-text' }, h('span', { className: 'qs-chatrow-title' }, p.title), p.last ? h('span', { className: 'qs-chatrow-last' }, p.last) : null),
      p.when ? h('span', { className: 'qs-chatrow-when' }, p.when) : null,
      p.unread ? h('span', { className: 'qs-chatrow-unread', role: 'img', 'aria-label': 'Unread reply' }) : h('span', { 'aria-hidden': 'true' }));
  }

  function DiscussButton(p) {
    return h('button', { type: 'button', className: cx('qs-btn', 'qs-btn-secondary', 'qs-discuss', p.className), onClick: p.onClick,
      'aria-label': p.count ? 'Discuss, ' + p.count + ' side chat' + (p.count === 1 ? '' : 's') : 'Discuss' },
      h(Icon, { name: 'side-chat', size: 14 }), p.label || 'Discuss',
      p.count ? h('span', { className: 'qs-discuss-count', 'aria-hidden': 'true' }, p.count) : null);
  }


  // ---- Dispatch rules: candidates as values, edited in a popover (README "Dispatch rules") ----

  // A panel anchored under the element that opens it. Escape or a click outside closes it and
  // focus goes back to the trigger. trigger is one element; the panel is a labelled dialog.
  function Popover(p) {
    var st = R.useState(false), open = p.open != null ? p.open : st[0];
    var box = R.useRef(null), panel = R.useRef(null);
    function set(v) { if (p.open == null) st[1](v); if (p.onOpenChange) p.onOpenChange(v); }
    R.useEffect(function () {
      if (!open) return;
      var trigger = box.current && box.current.firstElementChild;
      var first = panel.current && panel.current.querySelector('button, input, select, textarea, [tabindex]');
      if (first) first.focus();
      function down(e) { if (box.current && !box.current.contains(e.target)) set(false); }
      function key(e) { if (e.key === 'Escape') { e.stopPropagation(); set(false); if (trigger) trigger.focus(); } }
      document.addEventListener('mousedown', down);
      var el = panel.current; if (el) el.addEventListener('keydown', key);
      return function () { document.removeEventListener('mousedown', down); if (el) el.removeEventListener('keydown', key); };
    }, [open]);
    var trigger = R.cloneElement(p.trigger, { 'aria-expanded': open ? 'true' : 'false', 'aria-haspopup': 'dialog',
      onClick: function (e) { if (p.trigger.props.onClick) p.trigger.props.onClick(e); set(!open); } });
    return h('span', { ref: box, className: cx('qs-popover-anchor', p.className) }, trigger,
      open ? h('div', { ref: panel, role: 'dialog', 'aria-label': p.label, className: cx('qs-popover', p.align === 'end' && 'qs-popover-end'),
        style: { width: (p.width || 360) + 'px' } }, p.children) : null);
  }

  // One dispatch candidate as a value: mark, model (or harness), effort, tags, and in a pool the quota left.
  function CandidateChip(p) {
    var q = p.quotaLeft;
    return h('button', Object.assign({ type: 'button' }, rest(p, ['mark', 'text', 'mono', 'effort', 'tags', 'quotaLeft', 'problem', 'open', 'chosen', 'className']), {
      className: cx('qs-cand', p.open && 'qs-cand-open', p.chosen && 'qs-cand-chosen', p.className), title: p.title || p.text }),
      p.mark ? h('span', { className: 'qs-cand-mark', 'aria-hidden': 'true' }, p.mark) : null,
      h('span', { className: cx('qs-cand-text', p.mono && 'qs-mono') }, p.text),
      p.effort ? h('span', { className: 'qs-cand-meta' }, p.effort) : null,
      (p.tags || []).map(function (t, i) { return h('span', { key: i, className: 'qs-cand-meta qs-cand-tag' }, t); }),
      q != null ? h('span', { className: 'qs-cand-quota', title: Math.round(q) + '% quota left' },
        h('span', { className: 'qs-cand-bar', 'aria-hidden': 'true' }, h('span', { style: { width: Math.max(0, Math.min(100, q)) + '%' }, className: q < 20 ? 'qs-cand-bar-low' : undefined })),
        h('span', { className: 'qs-cand-meta' }, Math.round(q) + '%')) : null,
      p.problem ? h('span', { className: 'qs-cand-problem', role: 'img', 'aria-label': 'Has a problem', title: p.problem }) : null);
  }

  function FloorTag(p) {
    return h(F, null,
      h('svg', { width: 13, height: 13, viewBox: '0 0 16 16', 'aria-hidden': 'true', className: 'qs-icon' },
        h('path', { d: 'M2.5 11a5.5 5.5 0 0 1 11 0M8 11l2.5-3', fill: 'none', stroke: 'currentColor', strokeWidth: 1.8, strokeLinecap: 'round' })),
      h('span', null, p.percent + '%'));
  }

  // A rule's candidates: a chain (tried in order) or a pool (the most quota left wins; order doesn't matter).
  function CandidateSet(p) {
    var pool = p.mode === 'pool';
    var items = [];
    (p.items || []).forEach(function (it, i) {
      if (i > 0 && !pool) items.push(h('span', { key: 'c' + i, className: 'qs-cand-then', 'aria-hidden': 'true' }, h(Icon, { name: 'chevron-right', size: 14 })));
      items.push(h('span', { key: 'i' + i, role: 'listitem', className: 'qs-cand-item' }, it));
    });
    return h('div', { className: cx('qs-cand-set', pool && 'qs-cand-pool', p.className) },
      pool ? h('div', { className: 'qs-cand-note' }, "Takes whichever has the most quota left. Order doesn't matter.") : null,
      h('div', { role: 'list', 'aria-label': p.label, className: 'qs-cand-list' }, items, p.add || null));
  }

  // A model from the harness's list, or one typed under Other. "" is the harness default.
  function ModelPicker(p) {
    var st = R.useState(p.defaultValue || ''), value = p.value != null ? p.value : st[0];
    var o = R.useState(''), other = o[0];
    var openSt = R.useState(false), open = openSt[0];
    function pick(m) { if (p.value == null) st[1](m); if (p.onChange) p.onChange(m); openSt[1](false); o[1](''); }
    var choices = p.choices || [], listed = choices.some(function (c) { return c.id === value; });
    var rows = [{ id: '' }].concat(choices, value && !listed ? [{ id: value, note: 'custom' }] : []);
    var ph = p.placeholder || 'Harness default';
    return h(Popover, { label: p.label + ' choices', open: open, onOpenChange: openSt[1], width: p.width || 300, className: 'qs-popover-block',
      trigger: h('button', { type: 'button', role: 'combobox', 'aria-label': p.label, className: cx('qs-input qs-model', value && 'qs-mono') },
        h('span', { className: cx('qs-model-value', !value && 'qs-model-empty') }, value || ph), h(Icon, { name: 'chevron-down', size: 12 })) },
      h('div', { role: 'listbox', 'aria-label': p.label + ' choices', className: 'qs-model-list' },
        rows.map(function (c) {
          return h('button', { key: c.id || '\u0000', type: 'button', role: 'option', 'aria-selected': c.id === value ? 'true' : 'false', className: 'qs-model-row', onClick: function () { pick(c.id); } },
            h('span', { className: cx('qs-model-id', c.id ? 'qs-mono' : 'qs-model-empty') }, c.id || ph),
            c.note ? h('span', { className: 'qs-model-note' }, c.note) : null,
            c.id === value ? h(Icon, { name: 'check', size: 12 }) : null);
        }),
        p.loading ? h('div', { className: 'qs-model-note qs-model-pad' }, "Reading the harness's models…") : null,
        p.error ? h('div', { className: 'qs-model-note qs-model-pad' }, "Could not read the harness's models: " + p.error) : null),
      h('form', { className: 'qs-model-other', onSubmit: function (e) { e.preventDefault(); if (other.trim()) pick(other.trim()); } },
        h('span', { className: 'qs-model-note' }, "Other: a model the list doesn't show"),
        h('span', { className: 'qs-ce-row' },
          h('input', { className: 'qs-input qs-mono', value: other, placeholder: 'model id', 'aria-label': p.label + ', other', onChange: function (e) { o[1](e.target.value); } }),
          h(Button, { type: 'submit', disabled: !other.trim() }, 'Use'))));
  }

  // Everything about one candidate, one labelled line each: harness tiles, model, effort,
  // account, quota floor ("Skip when quota left for [scope] is below [n] %"), then move and remove.
  function CandidateEditor(p) {
    var label = p.label, lc = label.toLowerCase(), floor = p.floor;
    function sect(title, body) { return h('div', { className: 'qs-ce-sect' }, h('span', { className: 'qs-ce-label' }, title), body); }
    return h('div', { className: cx('qs-ce', p.className) },
      h('div', { className: 'qs-ce-title' }, p.title),
      sect('Harness', h('div', { role: 'radiogroup', 'aria-label': label + ' harness', className: 'qs-ce-tiles' },
        (p.harnesses || []).map(function (t) {
          var on = t.id === p.harness, name = t.note ? t.name + ' (' + t.note + ')' : t.name;
          return h('button', { key: t.id, type: 'button', role: 'radio', 'aria-checked': on ? 'true' : 'false', 'aria-label': name, title: name,
            className: 'qs-ce-tile', onClick: function () { if (p.onHarness) p.onHarness(t.id); } },
            h('span', { className: 'qs-cand-mark' }, t.mark), h('span', { className: 'qs-ce-tile-name' }, t.name));
        }))),
      sect('Model', p.model),
      p.efforts && p.efforts.length ? sect('Effort', h(SegmentedControl, { label: label + ' effort', className: 'qs-seg-stretch', value: p.effort || '',
        onChange: function (v) { if (p.onEffort) p.onEffort(v || null); },
        segments: [{ value: '', label: 'Default' }].concat(p.efforts.map(function (e) { return { value: e, label: e }; })) })) : null,
      p.pools && p.pools.length ? sect('Account', h(Select, { label: label + ' account pool', hideLabel: true, value: p.pool || '',
        onChange: function (e) { if (p.onPool) p.onPool(e.target.value || null); },
        options: [{ value: '', label: 'Default account' }].concat(p.pools.map(function (x) { return { value: x, label: 'Pool: ' + x }; })) })) : null,
      h('div', { className: 'qs-ce-floor' },
        h('div', { className: 'qs-ce-row qs-ce-floor-head' },
          h('span', { className: 'qs-ce-floor-words' }, h('span', { className: 'qs-ce-floor-title' }, 'Skip when quota is low'), h('span', { className: 'qs-ce-note' }, 'Try the next candidate instead.')),
          h('button', { type: 'button', role: 'switch', 'aria-checked': floor ? 'true' : 'false', 'aria-label': label + ' quota floor', className: 'qs-switch',
            onClick: function () { if (p.onFloor) p.onFloor(floor ? null : { scope: 'all_models', min_percent: 15 }); } }, h('span', null))),
        floor ? h('div', { className: 'qs-ce-floor-grid' },
          h('label', { className: 'qs-ce-sect' }, h('span', { className: 'qs-ce-label' }, 'When quota left for'),
            h('select', { className: 'qs-input qs-select', 'aria-label': label + ' floor scope', value: floor.scope, onChange: function (e) { p.onFloor(Object.assign({}, floor, { scope: e.target.value })); } },
              (p.scopes || []).map(function (s) { return h('option', { key: s[0], value: s[0] }, s[1]); }))),
          h('label', { className: 'qs-ce-sect' }, h('span', { className: 'qs-ce-label' }, 'is below %'),
            h('input', { className: 'qs-input qs-mono', inputMode: 'numeric', 'aria-label': label + ' floor percent', value: floor.min_percent,
              onChange: function (e) { p.onFloor(Object.assign({}, floor, { min_percent: Math.min(100, Math.max(0, Number(e.target.value) || 0)) })); } }))) : null),
      p.issues || null,
      h('div', { className: 'qs-ce-row qs-ce-actions' },
        p.onMove ? h(F, null,
          h(Button, { variant: 'ghost', disabled: !p.onMove.earlier, onClick: p.onMove.earlier, 'aria-label': 'Move ' + lc + ' earlier' }, h(Icon, { name: 'arrow-up', size: 14 }), ' Earlier'),
          h(Button, { variant: 'ghost', disabled: !p.onMove.later, onClick: p.onMove.later, 'aria-label': 'Move ' + lc + ' later' }, h(Icon, { name: 'arrow-down', size: 14 }), ' Later')) : null,
        h('span', { style: { flex: 1 } }),
        h(Button, { variant: 'ghost', onClick: p.onRemove, 'aria-label': 'Remove ' + lc }, h(Icon, { name: 'close', size: 14 }), ' Remove')));
  }


  // Instance admin (the Quark Cloud Platform scope) and the fleet view: StatTile, Meter, Menu, ScopeMark,
  // ScopeStrip, AlarmRow, StackBar, GroupChip, NodeCard, TreeCell and LineChart. Mirrors the app's
  // ui/Stat, Meter, Menu, Scope, AlarmRow, Fleet and LineChart.
  function StatTile(p) {
    return h('div', { className: cx('qs-stat', p.level && 'qs-stat-' + p.level, p.className) },
      h('span', { className: 'qs-stat-label' }, p.label),
      h('span', { className: 'qs-stat-value' }, p.value),
      p.context ? h('span', { className: 'qs-stat-context' }, p.context) : null,
      p.children || null);
  }
  function meterLevel(v, warnAt, critAt) { return v >= (critAt || 90) ? 'crit' : v >= (warnAt || 80) ? 'warn' : 'ok'; }
  function Meter(p) {
    var known = p.percent !== null && p.percent !== undefined && isFinite(p.percent);
    var v = known ? Math.max(0, Math.min(100, Math.round(p.percent))) : 0;
    var lv = meterLevel(v, p.warnAt, p.critAt);
    return h('div', { className: cx('qs-meter', p.compact && 'qs-meter-compact', p.className), 'data-level': known ? lv : undefined },
      h('div', { className: 'qs-meter-track', role: 'meter', 'aria-label': p.label, 'aria-valuemin': 0, 'aria-valuemax': 100, 'aria-valuenow': known ? v : undefined,
        'aria-valuetext': known ? v + '%' + (lv === 'ok' ? '' : lv === 'warn' ? ', high' : ', critical') : 'Not known' },
        known ? h('span', { className: 'qs-meter-fill qs-meter-' + lv, style: { width: v + '%' } }) : null),
      h('span', { className: 'qs-meter-value', 'aria-hidden': 'true' }, known ? v + '%' : '—'));
  }
  // A static menu, as the app's ui/Menu draws it open: labelled groups of items, a check on the current one.
  function Menu(p) {
    return h('div', { className: cx('qs-menu', p.className), role: 'menu', 'aria-label': p.label },
      (p.groups || []).map(function (g, gi) {
        return h(F, { key: gi },
          gi > 0 ? h('div', { className: 'qs-menu-sep', role: 'separator' }) : null,
          g.label ? h('div', { className: 'qs-menu-label' }, g.label) : null,
          (g.items || []).map(function (it, ii) {
            return h('button', { key: ii, type: 'button', role: 'menuitem', className: cx('qs-menu-item', it.danger && 'qs-menu-danger'), onClick: it.onSelect },
              it.lead || null,
              h('span', { className: 'qs-menu-text' }, it.label, it.description ? h('small', null, it.description) : null),
              it.trail || null,
              it.current ? h(Icon, { name: 'check', size: 14 }) : null);
          }));
      }));
  }
  function initialsOf(name) { return String(name || '?').split(/\s+/).filter(Boolean).slice(0, 2).map(function (w) { return w[0]; }).join('').toUpperCase(); }
  function ScopeMark(p) {
    var size = p.size || 26, st = { width: size, height: size };
    if (p.org === undefined) return h('span', { className: cx('qs-scopemark qs-scopemark-platform', p.className), style: st, 'aria-hidden': 'true' }, h(Icon, { name: 'server', size: Math.round(size * 0.55) }));
    return h('span', { className: cx('qs-scopemark', p.className), style: st, 'aria-hidden': 'true' }, initialsOf(p.org));
  }
  // A person's round mark: their GitHub avatar wherever their full name appears; initials only while it loads or if it fails.
  function PersonMark(p) {
    var size = p.size || 24, px = size * 2, src = null;
    if (p.avatarUrl) { try { var u = new URL(p.avatarUrl); u.searchParams.set('s', String(px)); src = u.toString(); } catch (e) { src = null; } }
    else if (p.login) src = 'https://github.com/' + encodeURIComponent(String(p.login).replace(/^@/, '')) + '.png?size=' + px;
    var st = window.React.useState('loading'), state = src ? st[0] : 'none';
    return h('span', { className: cx('qs-personmark', 'qs-personmark-' + size, p.className), role: p.label ? 'img' : undefined, 'aria-label': p.label, 'aria-hidden': p.label ? undefined : 'true' },
      state !== 'loaded' ? initialsOf(p.name) : null,
      src && state !== 'failed' ? h('img', { src: src, alt: '', width: size, height: size, draggable: false, loading: 'lazy', referrerPolicy: 'no-referrer',
        onLoad: function () { st[1]('loaded'); }, onError: function () { st[1]('failed'); }, style: state === 'loaded' ? null : { opacity: 0 } }) : null);
  }
  function ScopeStrip(p) {
    return h('div', { className: 'qs-scopestrip', role: 'note' }, h(ScopeMark, { size: 18 }),
      h('span', null, h('strong', null, 'Instance admin.'), ' ',
        p.children || h(F, null, 'What you see and change here covers every org', p.host ? h(F, null, ' on ', h('span', { className: 'qs-mono' }, p.host)) : null, '.')));
  }
  var ALARM_WORD = { needs: 'Needs you', busy: 'Repairing', warn: 'Watching', done: 'Repaired' };
  function AlarmRow(p) {
    var body = [
      h('span', { key: 's', className: 'qs-alarm-state' }, h(StatePill, { state: p.state, label: p.label || ALARM_WORD[p.state] })),
      h('span', { key: 'b', className: 'qs-alarm-body' }, h('span', { className: 'qs-alarm-title' }, p.title),
        p.where ? h('span', { className: 'qs-alarm-meta' }, p.where) : null, p.note ? h('span', { className: 'qs-alarm-meta' }, p.note) : null),
      p.since ? h('span', { key: 't', className: 'qs-alarm-since' }, p.since) : null,
      p.onOpen ? h(Icon, { key: 'i', name: 'chevron-right', size: 14, className: 'qs-alarm-chev' }) : null];
    var cls = cx('qs-alarm', p.selected && 'qs-alarm-selected', p.onOpen && 'qs-alarm-button');
    return p.onOpen ? h('button', { type: 'button', className: cls, onClick: p.onOpen, 'aria-current': p.selected || undefined }, body) : h('div', { className: cls }, body);
  }
  var GROUP_FILL = ['var(--busy)', 'var(--ok)', 'var(--agent)', 'var(--warn)', 'var(--action)', 'var(--ink-3)'];
  function StackBar(p) {
    var segs = p.segments || [], used = segs.reduce(function (n, s) { return n + s.percent; }, 0);
    return h('div', { className: 'qs-stack', role: 'img', 'aria-label': p.label + ': ' + segs.map(function (s) { return s.label + ' ' + Math.round(s.percent) + '%'; }).join(', ') + '; ' + Math.max(0, Math.round(100 - used)) + '% free' },
      segs.map(function (s, i) { return h('span', { key: i, title: s.detail || s.label, style: { width: s.percent + '%', background: GROUP_FILL[s.group % GROUP_FILL.length] } }, s.percent >= 9 ? s.label : ''); }));
  }
  function GroupChip(p) {
    return h('span', { className: 'qs-groupchip' }, h('i', { 'aria-hidden': 'true', style: { background: GROUP_FILL[(p.group || 0) % GROUP_FILL.length] } }), h('span', null, p.children));
  }
  function NodeCard(p) {
    return h('section', { className: cx('qs-node', p.warn && 'qs-node-warn'), 'aria-label': p.name },
      h('div', { className: 'qs-node-head' },
        p.onOpen ? h('button', { type: 'button', className: 'qs-node-name qs-node-link', onClick: p.onOpen }, p.name) : h('span', { className: 'qs-node-name' }, p.name),
        p.sub ? h('span', { className: 'qs-node-sub' }, p.sub) : null, h('span', { style: { marginLeft: 'auto' } }, p.state)),
      h('div', { className: 'qs-node-mem' }, h('div', { className: 'qs-node-memhead' }, h('span', null, 'Memory by what runs here'), h('span', null, p.memory == null ? '—' : Math.round(p.memory) + '% used')),
        h(StackBar, { segments: p.segments, label: 'Memory on ' + p.name })),
      h('div', { className: 'qs-node-meters' },
        h('div', null, 'CPU', h(Meter, { percent: p.cpu, label: 'CPU, ' + p.name, compact: true })),
        h('div', null, 'Disk', h(Meter, { percent: p.disk, label: 'Disk, ' + p.name, compact: true }))),
      p.chips ? h('div', { className: 'qs-node-chips' }, p.chips) : null,
      p.note ? h('div', { className: 'qs-node-note' }, p.note) : null);
  }
  function TreeCell(p) {
    return h('div', { className: 'qs-tree', style: { paddingLeft: (p.depth || 0) * 22 } },
      p.expanded === undefined ? h('span', { className: 'qs-tree-gap' }) :
        h('button', { type: 'button', className: 'qs-tree-toggle', onClick: p.onToggle, 'aria-expanded': p.expanded, 'aria-label': p.expanded ? 'Collapse' : 'Expand' }, h(Icon, { name: p.expanded ? 'chevron-down' : 'chevron-right', size: 12 })),
      h('span', { className: 'qs-tree-text' }, h('span', { className: cx('qs-tree-name', p.strong && 'qs-tree-strong') }, p.name), p.sub ? h('span', { className: 'qs-tree-sub' }, p.sub) : null));
  }
  function LineChart(p) {
    var series = p.series || [], n = Math.max(2, Math.max.apply(null, series.map(function (s) { return s.points.length; }).concat([2])));
    function X(i) { return (i / (n - 1)) * 640; }
    function Y(v) { return 100 - Math.max(0, Math.min(100, v)); }
    function path(pts) { var d = '', pen = false; pts.forEach(function (v, i) { if (v === null || !isFinite(v)) { pen = false; return; } d += (pen ? 'L' : 'M') + X(i).toFixed(1) + ',' + Y(v).toFixed(1); pen = true; }); return d; }
    return h('figure', { className: 'qs-chart' },
      h('div', { className: 'qs-chart-legend' }, series.map(function (s) { return h('span', { key: s.label }, h('i', { 'aria-hidden': 'true', style: { background: s.color } }), s.label); }),
        p.threshold !== undefined ? h('span', { style: { marginLeft: 'auto' } }, 'Dashed line: ' + p.threshold + '% alarm') : null),
      h('svg', { viewBox: '0 0 640 100', preserveAspectRatio: 'none', width: '100%', height: p.height || 120, role: 'img', 'aria-label': p.label, className: 'qs-chart-plot' },
        p.threshold !== undefined ? h('line', { x1: 0, x2: 640, y1: Y(p.threshold), y2: Y(p.threshold), stroke: 'var(--warn)', strokeWidth: 1, strokeDasharray: '4 4', vectorEffect: 'non-scaling-stroke' }) : null,
        series.map(function (s) { return h('path', { key: s.label, d: path(s.points), fill: 'none', stroke: s.color, strokeWidth: 2, vectorEffect: 'non-scaling-stroke', strokeLinejoin: 'round' }); })),
      (p.from || p.to) ? h('figcaption', { className: 'qs-chart-axis' }, h('span', null, p.from), h('span', null, p.to)) : null);
  }

  // A runtime's live map: HostColumn, WorkerChip and MapLinks. Mirrors the app's ui/RuntimeMap. Sizes are
  // fixed, so the lines come from a chip's column and row and are never measured.
  var MAP = { column: 200, gap: 16, head: 200, chip: 46, step: 54, pad: 8 };
  function mapWidth(columns) { return Math.max(0, columns * (MAP.column + MAP.gap) - MAP.gap); }
  function mapHeight(rows) { return MAP.head + Math.max(3, rows) * MAP.step + 44; }
  function HostColumn(p) {
    return h('section', { className: cx('qs-hostcol', 'qs-hostcol-' + (p.look || 'awake'), p.selected && 'qs-hostcol-selected'), 'aria-label': p.name,
      style: { left: p.index * (MAP.column + MAP.gap), width: MAP.column, height: mapHeight(p.rows) } },
      h('div', { className: 'qs-hostcol-head' },
        p.onOpen ? h('button', { type: 'button', className: 'qs-hostcol-name qs-hostcol-link', onClick: p.onOpen }, p.name) : h('span', { className: 'qs-hostcol-name' }, p.name),
        h('span', { className: 'qs-hostcol-state' }, p.state),
        h('span', { className: 'qs-hostcol-meta' }, p.meta),
        h('div', { className: 'qs-hostcol-meters' }, 'CPU', h(Meter, { percent: p.cpu, label: 'CPU, ' + p.name, compact: true }),
          'Memory', h(Meter, { percent: p.memory, label: 'Memory, ' + p.name, compact: true }))),
      h('span', { className: 'qs-hostcol-heading', style: { top: MAP.head - 22 } }, p.heading),
      h('ul', { className: 'qs-hostcol-chips' }, p.children),
      h('div', { className: 'qs-hostcol-foot' }, p.foot));
  }
  function WorkerChip(p) {
    return h('li', { className: cx('qs-workerchip', p.asks ? 'qs-workerchip-asks' : p.faded && 'qs-workerchip-faded'),
      style: { top: MAP.head + p.row * MAP.step, left: MAP.pad, right: MAP.pad, height: MAP.chip } },
      h('span', { className: 'qs-workerchip-line' }, h('i', { 'aria-hidden': 'true', style: { background: GROUP_FILL[p.group % GROUP_FILL.length] } }), h('span', { className: 'qs-workerchip-name' }, p.name)),
      h('span', { className: 'qs-workerchip-line' }, p.dot || null, h('span', { className: 'qs-workerchip-detail' }, p.detail)));
  }
  function MapLinks(p) {
    function y(row) { return MAP.head + row * MAP.step + MAP.chip / 2; }
    return h('svg', { className: 'qs-maplinks', 'aria-hidden': 'true', width: mapWidth(p.columns), height: mapHeight(p.rows) },
      (p.links || []).map(function (l, i) {
        var x1 = l.from[0] * (MAP.column + MAP.gap) + MAP.column - MAP.pad, x2 = l.to[0] * (MAP.column + MAP.gap) + MAP.pad, m = (x1 + x2) / 2, y1 = y(l.from[1]), y2 = y(l.to[1]);
        return h('path', { key: i, d: 'M' + x1 + ' ' + y1 + ' C' + m + ' ' + y1 + ' ' + m + ' ' + y2 + ' ' + x2 + ' ' + y2, fill: 'none', strokeWidth: 1.5,
          stroke: GROUP_FILL[l.group % GROUP_FILL.length], strokeDasharray: l.dashed ? '4 3' : undefined });
      }));
  }

  // Agent work at a glance: Lane, LaneCard, EventSpark, CostBar, CostKey and SlotTrack. The inbox, the
  // recap, the dispatch queue and the cost waterfall are built from these. Mirrors the app's ui/ parts.
  function Lane(p) {
    var none = window.React.Children.toArray(p.children).length === 0;
    return h('section', { className: cx('qs-lane', p.framed !== false && 'qs-lane-framed', p.className), 'aria-label': p.title },
      h('h2', { className: 'qs-lane-head' }, h(StateShape, { state: p.state }), h('span', { className: 'qs-lane-title' }, p.title),
        p.count !== undefined ? h('span', { className: 'qs-lane-count' }, p.count) : null),
      none ? h('p', { className: 'qs-lane-empty' }, p.empty || 'Nothing here.') : p.children);
  }
  function LaneCard(p) {
    var title = h('span', { className: 'qs-lanecard-title' }, p.title);
    return h('article', { className: cx('qs-lanecard', 'qs-lanecard-' + p.state, p.className) },
      h('div', { className: 'qs-lanecard-meta' },
        h('span', { className: 'qs-lanecard-kind' }, p.kind),
        p.project ? h('span', { className: 'qs-lanecard-project' }, p.project) : null,
        p.when ? h('span', { className: 'qs-lanecard-when' }, p.when) : null,
        h('span', { className: 'qs-sr' }, STATE_WORD[p.state])),
      p.href ? h('a', { className: 'qs-lanecard-link', href: p.href }, title) : title,
      p.detail ? h('span', { className: 'qs-lanecard-detail' }, p.detail) : null,
      p.children,
      p.actions ? h('div', { className: 'qs-lanecard-actions' }, p.actions) : null,
      p.error ? h('p', { role: 'alert', className: 'qs-lanecard-error' }, p.error) : null);
  }

  function EventSpark(p) {
    var bars = p.bars || [], t = p.threshold;
    var max = bars.reduce(function (m, b) { return Math.max(m, b.n); }, Math.max(1, t ? t.at : 0));
    return h('figure', { className: cx('qs-spark', p.className) },
      h('div', { className: 'qs-spark-plot', role: 'img', 'aria-label': p.label, style: { height: p.height || 48 } },
        t ? h('span', { className: 'qs-spark-line', 'aria-hidden': 'true', title: t.label, style: { bottom: (t.at / max) * 100 + '%' } }) : null,
        bars.map(function (b, i) {
          return h('span', { key: i, className: 'qs-spark-slot', title: b.label },
            h('i', { className: b.state ? 'qs-spark-' + b.state : b.n ? 'qs-spark-some' : undefined, style: { height: b.n ? Math.max(12, (b.n / max) * 100) + '%' : 2 } }));
        })),
      p.from || p.to || t ? h('figcaption', { className: 'qs-spark-ends' }, h('span', null, p.from), t ? h('span', { className: 'qs-spark-note' }, t.label) : null, h('span', null, p.to)) : null);
  }

  // Kinds take these in order, so a kind has one color in every bar beside its CostKey.
  var COST_FILL = ['var(--busy)', 'var(--agent)', 'color-mix(in srgb, var(--busy) 45%, transparent)', 'var(--ink-4)', 'var(--ink-3)'];
  function CostBar(p) {
    var segs = (p.segments || []).filter(function (s) { return s.value > 0; });
    var total = segs.reduce(function (n, s) { return n + s.value; }, 0);
    function at(n) { return p.max > 0 ? Math.min(100, Math.max(0, (n / p.max) * 100)) : 0; }
    return h('div', { className: cx('qs-cost', p.className) },
      h('div', { className: 'qs-cost-track', role: 'img', 'aria-label': p.label },
        h('div', { className: 'qs-cost-bar', style: { left: 'min(' + at(p.start || 0) + '%, calc(100% - 3px))', width: at(total) + '%' } },
          segs.map(function (s) { return h('span', { key: s.kind, title: s.label, style: { width: (s.value / total) * 100 + '%', background: COST_FILL[s.kind % COST_FILL.length] } }); }))),
      h('span', { className: 'qs-cost-value' }, p.value));
  }
  function CostKey(p) {
    return h('ul', { className: cx('qs-costkey', p.className) }, (p.kinds || []).map(function (k, i) {
      return h('li', { key: k.label }, h('i', { 'aria-hidden': 'true', style: { background: COST_FILL[i % COST_FILL.length] } }), k.label,
        k.value !== undefined ? h('span', { className: 'qs-costkey-value' }, k.value) : null);
    }));
  }

  function SlotTrack(p) {
    var free = [];
    for (var i = 0; i < (p.free || 0); i++) free.push(h('i', { key: 'free-' + i, 'aria-hidden': 'true', className: 'qs-slot qs-slot-free' }));
    return h('div', { className: cx('qs-slots', p.held && 'qs-slots-held', p.className), role: 'group', 'aria-label': p.label },
      h('span', { className: 'qs-slots-label' }, p.mark || null, h('span', null, p.label)),
      h('span', { className: 'qs-slots-cells' }, (p.slots || []).map(function (s, n) {
        var o = { key: n, title: s.label, 'aria-label': s.label, className: 'qs-slot qs-slot-' + s.state };
        return s.href ? h('a', Object.assign(o, { href: s.href })) : h('span', Object.assign(o, { role: 'img' }));
      }), free),
      p.note ? h('span', { className: 'qs-slots-note' }, p.note) : null);
  }

  window.QS = Object.assign(window.QS || {}, {
    Button: Button, FilterChip: FilterChip, StatusDot: StatusDot, Badge: Badge, ProductMark: ProductMark,
    OptionCard: OptionCard, FieldList: FieldList, AgentCallout: AgentCallout, EvidenceList: EvidenceList,
    TierChip: TierChip, RingChip: RingChip, RuleState: RuleState, AiLabel: AiLabel, Countdown: Countdown, AccuracyMeter: AccuracyMeter,
    TextInput: TextInput, Textarea: Textarea, Table: Table, Pagination: Pagination, Select: Select, CodeBlock: CodeBlock, Drawer: Drawer,
    Icon: Icon, ICON_NAMES: ICON_NAMES, IconButton: IconButton, SegmentedControl: SegmentedControl, Tabs: Tabs, KindMark: KindMark,
    ArtifactCard: ArtifactCard, ObjectRef: ObjectRef, Prose: Prose, CommentThread: CommentThread, ThreadCard: ThreadCard, CommentPin: CommentPin,
    ActivityLog: ActivityLog, ActivityChip: ActivityChip, railFor: railFor,
    StatePill: StatePill, CitedAnswer: CitedAnswer, Cite: Cite, SuggestionCard: SuggestionCard, BriefCard: BriefCard,
    QueuedNote: QueuedNote, StepRow: StepRow, Trail: Trail, ChatRow: ChatRow, DiscussButton: DiscussButton,
    Highlight: Highlight, SearchBox: SearchBox, SectionNav: SectionNav, SettingGroup: SettingGroup, SettingRow: SettingRow,
    Popover: Popover, CandidateChip: CandidateChip, FloorTag: FloorTag, CandidateSet: CandidateSet, ModelPicker: ModelPicker, CandidateEditor: CandidateEditor,
    QuarkLoader: QuarkLoader, WAKING_LINES: WAKING_LINES,
    StatTile: StatTile, Meter: Meter, meterLevel: meterLevel, Menu: Menu, ScopeMark: ScopeMark, ScopeStrip: ScopeStrip, PersonMark: PersonMark, AlarmRow: AlarmRow,
    StackBar: StackBar, GroupChip: GroupChip, GROUP_FILL: GROUP_FILL, NodeCard: NodeCard, TreeCell: TreeCell, LineChart: LineChart,
    HostColumn: HostColumn, WorkerChip: WorkerChip, MapLinks: MapLinks, mapWidth: mapWidth, mapHeight: mapHeight,
    Lane: Lane, LaneCard: LaneCard, EventSpark: EventSpark, CostBar: CostBar, CostKey: CostKey, COST_FILL: COST_FILL, SlotTrack: SlotTrack
  });
})();
