/* Kocek 2.0: Quick-Add kalkulator 3 detik, edit modal, idempotensi, format rupiah, kalender & kategori. */
if ('serviceWorker' in navigator) {
  window.addEventListener('load', function () {
    navigator.serviceWorker.register('/sw.js').catch(function () {});
  });
}

(function () {
  'use strict';

  function siap(fn) {
    if (document.readyState !== 'loading') fn();
    else document.addEventListener('DOMContentLoaded', fn);
  }

  function cents(display) {
    var teks = String(display || '').trim();
    var negatif = /^\s*-/.test(teks);
    var angka = teks.replace(/\D/g, '').replace(/^0+(?=\d)/, '');
    if (!angka) return '';
    if (angka === '0') return '0';
    return (negatif ? '-' : '') + angka + '00';
  }

  function formatIdInt(n) {
    var neg = n < 0;
    var abs = Math.round(Math.abs(n));
    return (neg ? '-' : '') + abs.toLocaleString('id-ID');
  }

  function buatUuid() {
    if (window.crypto && typeof window.crypto.randomUUID === 'function') {
      return window.crypto.randomUUID();
    }
    if (window.crypto && typeof window.crypto.getRandomValues === 'function') {
      var b = new Uint8Array(16);
      window.crypto.getRandomValues(b);
      b[6] = (b[6] & 0x0f) | 0x40;
      b[8] = (b[8] & 0x3f) | 0x80;
      var hex = Array.from(b, function (x) { return x.toString(16).padStart(2, '0'); }).join('');
      return hex.slice(0, 8) + '-' + hex.slice(8, 12) + '-' + hex.slice(12, 16) + '-' + hex.slice(16, 20) + '-' + hex.slice(20);
    }
    return 'k-' + Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 10);
  }

  function isiRefKeys(root) {
    (root || document).querySelectorAll('[data-ref-key]').forEach(function (el) {
      el.value = buatUuid();
    });
  }

  /* Parser aritmetika aman (+, -, *, /) tanpa eval(). */
  function evalCalc(raw) {
    var clean = String(raw || '').replace(/\./g, '').replace(/\s+/g, '');
    if (!clean) return { valid: false, rupiah: 0, hasOp: false };
    clean = clean.replace(/[+\-*/]+$/, '');
    if (!clean) return { valid: false, rupiah: 0, hasOp: false };

    var tokens = [];
    var i = 0;
    var hasOp = false;
    while (i < clean.length) {
      var ch = clean[i];
      if (ch === '+' || ch === '-' || ch === '*' || ch === '/') {
        if (tokens.length === 0 && ch === '-') {
          i++;
          var startNeg = i;
          while (i < clean.length && /\d/.test(clean[i])) i++;
          if (startNeg === i) return { valid: false, rupiah: 0, hasOp: false };
          tokens.push(-Number(clean.slice(startNeg, i)));
          continue;
        }
        hasOp = true;
        tokens.push(ch);
        i++;
      } else if (/\d/.test(ch)) {
        var start = i;
        while (i < clean.length && /\d/.test(clean[i])) i++;
        tokens.push(Number(clean.slice(start, i)));
      } else {
        return { valid: false, rupiah: 0, hasOp: false };
      }
    }
    if (tokens.length === 0 || typeof tokens[0] !== 'number') {
      return { valid: false, rupiah: 0, hasOp: hasOp };
    }

    var pass1 = [tokens[0]];
    for (var j = 1; j < tokens.length; j += 2) {
      var op = tokens[j];
      var rhs = tokens[j + 1];
      if (typeof rhs !== 'number') break;
      if (op === '*') {
        pass1[pass1.length - 1] = pass1[pass1.length - 1] * rhs;
      } else if (op === '/') {
        if (rhs === 0) return { valid: false, rupiah: 0, hasOp: true };
        pass1[pass1.length - 1] = pass1[pass1.length - 1] / rhs;
      } else {
        pass1.push(op, rhs);
      }
    }

    var total = pass1[0];
    for (var k = 1; k < pass1.length; k += 2) {
      if (pass1[k] === '+') total += pass1[k + 1];
      else if (pass1[k] === '-') total -= pass1[k + 1];
    }
    if (!Number.isFinite(total)) return { valid: false, rupiah: 0, hasOp: hasOp };
    var rounded = Math.round(total);
    return { valid: rounded > 0, rupiah: rounded, hasOp: hasOp };
  }

  function formatExprDisplay(expr) {
    return String(expr || '').replace(/\d+/g, function (m) {
      var n = Number(m);
      return Number.isFinite(n) ? n.toLocaleString('id-ID') : m;
    }).replace(/\*/g, ' × ').replace(/\//g, ' ÷ ').replace(/\+/g, ' + ').replace(/-/g, ' − ');
  }

  function showToast(msg, isError) {
    var root = document.getElementById('toast-root');
    if (!root) return;
    var el = document.createElement('div');
    el.className = 'toast' + (isError ? ' toast-error' : '');
    el.textContent = msg;
    root.appendChild(el);
    requestAnimationFrame(function () { el.classList.add('is-visible'); });
    setTimeout(function () {
      el.classList.remove('is-visible');
      setTimeout(function () { el.remove(); }, 220);
    }, 2600);
  }

  var PRIV_KEY = 'kocek_hide_saldo';

  function isPrivOn() {
    try { return localStorage.getItem(PRIV_KEY) === '1'; }
    catch (e) { return document.documentElement.classList.contains('is-priv'); }
  }

  function maskPrivInput(input, hide) {
    if (hide) {
      if (document.activeElement === input || !input.value || input.dataset.privMasked === '1') return;
      input.dataset.privRaw = input.value;
      input.dataset.privMasked = '1';
      input.value = '••••••';
    } else if (input.dataset.privMasked === '1') {
      input.value = input.dataset.privRaw || '';
      delete input.dataset.privMasked;
      delete input.dataset.privRaw;
    }
  }

  function applyPrivacy(hide) {
    document.documentElement.classList.toggle('is-priv', hide);
    document.querySelectorAll('[data-priv-toggle]').forEach(function (btn) {
      var label = hide ? 'Tampilkan saldo' : 'Sembunyikan saldo';
      btn.setAttribute('aria-pressed', hide ? 'true' : 'false');
      btn.setAttribute('aria-label', label);
      btn.setAttribute('title', label);
    });
    document.querySelectorAll('[data-priv]').forEach(function (el) {
      if (el.dataset.privRaw === undefined) el.dataset.privRaw = el.textContent;
      if (hide) {
        var mask = el.getAttribute('data-priv') === 'short' ? '••••' : 'Rp ••••••';
        var prefix = el.getAttribute('data-priv-prefix') || '';
        el.textContent = prefix + mask;
      } else {
        el.textContent = el.dataset.privRaw;
      }
      el.setAttribute('data-priv-ready', '1');
    });
    document.querySelectorAll('[data-priv-select]').forEach(function (sel) {
      sel.querySelectorAll('option[data-priv-opt]').forEach(function (opt) {
        if (opt.dataset.privRaw === undefined) opt.dataset.privRaw = opt.textContent;
        opt.textContent = hide ? (opt.getAttribute('data-priv-opt') + ' (••••)') : opt.dataset.privRaw;
      });
      sel.setAttribute('data-priv-ready', '1');
    });
    document.querySelectorAll('[data-priv-input]').forEach(function (input) {
      maskPrivInput(input, hide);
      input.setAttribute('data-priv-ready', '1');
    });
  }

  siap(function () {
    isiRefKeys();

    window.addEventListener('pageshow', function (ev) {
      if (ev.persisted) isiRefKeys();
      applyPrivacy(isPrivOn());
    });

    /* Input rupiah standar: sinkron ke field cents tersembunyi. */
    document.querySelectorAll('[data-money]').forEach(function (input) {
      var hidden = document.getElementById(input.getAttribute('data-money'));
      if (!hidden) return;

      function sinkron() {
        if (input.dataset.privMasked === '1') return;
        hidden.value = cents(input.value);
      }

      function rapikan() {
        var teks = String(input.value || '').trim();
        var negatif = /^\s*-/.test(teks);
        var angka = teks.replace(/\D/g, '');
        input.value = angka
          ? (negatif ? '-' : '') + Number(angka).toLocaleString('id-ID')
          : '';
        sinkron();
      }

      input.addEventListener('input', sinkron);
      input.addEventListener('blur', rapikan);
      if (input.form) input.form.addEventListener('submit', sinkron);
      if (input.value) rapikan(); else sinkron();
    });

    document.querySelectorAll('[data-priv-input]').forEach(function (input) {
      input.addEventListener('focus', function () { maskPrivInput(input, false); });
      input.addEventListener('blur', function () { if (isPrivOn()) maskPrivInput(input, true); });
    });
    document.querySelectorAll('[data-priv-toggle]').forEach(function (btn) {
      btn.addEventListener('click', function () {
        var next = !isPrivOn();
        try { localStorage.setItem(PRIV_KEY, next ? '1' : '0'); } catch (e) {}
        applyPrivacy(next);
      });
    });
    window.addEventListener('storage', function (ev) {
      if (ev.key === PRIV_KEY) applyPrivacy(ev.newValue === '1');
    });
    applyPrivacy(isPrivOn());

    /* Form halaman transaksi penuh: buka akun tujuan saat transfer. */
    var kindRadios = document.querySelectorAll('.kind-seg input[name="kind"]');
    var transferDetails = document.getElementById('transfer-details');
    var tujuanSel = document.getElementById('akun_tujuan_id');
    var jumlahLabel = document.querySelector('label[for="jumlah"]');
    var jumlahHint = document.getElementById('jumlah-hint');
    if (kindRadios.length) {
      var sinkronJenis = function () {
        var kindChecked = document.querySelector('.kind-seg input[name="kind"]:checked');
        var kindValue = kindChecked ? kindChecked.value : 'pengeluaran';
        var isTransfer = kindValue === 'transfer';
        var isAdjust = kindValue === 'penyesuaian';
        if (transferDetails) {
          transferDetails.open = isTransfer;
          transferDetails.hidden = !isTransfer;
        }
        if (tujuanSel) {
          tujuanSel.required = isTransfer;
          if (!isTransfer) tujuanSel.value = '';
        }
        if (jumlahLabel) {
          jumlahLabel.textContent = isAdjust ? 'Selisih saldo (rupiah, boleh negatif)' : 'Jumlah (rupiah)';
        }
        var jumlahInput = document.getElementById('jumlah');
        if (jumlahInput) {
          jumlahInput.setAttribute('inputmode', isAdjust ? 'text' : 'numeric');
        }
        if (jumlahHint) {
          jumlahHint.hidden = !isAdjust;
        }
      };
      kindRadios.forEach(function (radio) { radio.addEventListener('change', sinkronJenis); });
      sinkronJenis();
    }

    /* Menu drawer mobile. */
    var sidebar = document.getElementById('app-sidebar');
    var backdrop = document.getElementById('sidebar-backdrop');
    var toggleBtn = document.querySelector('[data-menu-toggle]');
    var closeBtns = document.querySelectorAll('[data-menu-close]');
    function setMenu(open) {
      if (!sidebar || !backdrop) return;
      lockScroll(open);
      sidebar.classList.toggle('is-open', open);
      backdrop.classList.toggle('is-open', open);
      if (toggleBtn) toggleBtn.setAttribute('aria-expanded', open ? 'true' : 'false');
    }
    if (toggleBtn) toggleBtn.addEventListener('click', function () { setMenu(true); });
    closeBtns.forEach(function (btn) { btn.addEventListener('click', function () { setMenu(false); }); });

    /* Swatch pemilih warna kategori. */
    document.querySelectorAll('[data-swatch-target]').forEach(function (wrap) {
      var target = document.getElementById(wrap.getAttribute('data-swatch-target'));
      if (!target) return;
      wrap.querySelectorAll('[data-color]').forEach(function (btn) {
        btn.addEventListener('click', function () {
          target.value = btn.getAttribute('data-color');
          wrap.querySelectorAll('[data-color]').forEach(function (b) { b.classList.remove('is-selected'); });
          btn.classList.add('is-selected');
        });
      });
    });

    /* ============================================================
       MODAL CATAT KILAT + KALKULATOR 3 DETIK
       ============================================================ */
    var qModal = document.getElementById('quick-modal');
    var qForm = document.getElementById('quick-form');
    var qKindInput = document.getElementById('q-kind');
    var qCentsInput = document.getElementById('q-cents');
    var qExprInput = document.getElementById('q-expr-input');
    var qExprPreview = document.getElementById('q-expr-preview');
    var qKatField = document.getElementById('q-kat-field');
    function qKatValue() {
      var c = document.querySelector('.q-cat-pick input[name="kategori_id"]:checked');
      return c ? c.value : '';
    }
    function setQKat(id) {
      document.querySelectorAll('.q-cat-pick input[name="kategori_id"]').forEach(function (r) { r.checked = r.value === String(id || ''); });
      document.querySelectorAll('[data-q-cat-chip]').forEach(function (c) { c.classList.toggle('is-active', qKatValue() === c.getAttribute('data-q-cat-chip')); });
    }
    var qTujuanField = document.getElementById('q-tujuan-field');
    var qTujuanSelect = document.getElementById('q-tujuan');
    var qRecentWrap = document.getElementById('q-recent-wrap');
    var qTanggal = document.getElementById('q-tanggal');
    var qCatatan = document.getElementById('q-catatan');
    var qError = document.getElementById('q-error');
    var qSubmit = document.getElementById('q-submit');
    var rawExpr = '';

    function renderCalc() {
      if (!qExprInput || !qCentsInput) return;
      if (!rawExpr) {
        qExprInput.value = '';
        if (qExprPreview) qExprPreview.textContent = '';
        qCentsInput.value = '';
        return;
      }
      var res = evalCalc(rawExpr);
      qExprInput.value = formatExprDisplay(rawExpr);
      if (qExprPreview) {
        if (res.hasOp && res.rupiah > 0) {
          qExprPreview.textContent = '= Rp ' + formatIdInt(res.rupiah);
        } else {
          qExprPreview.textContent = '';
        }
      }
      qCentsInput.value = res.valid ? String(res.rupiah) + '00' : '';
    }

    function pushCalcKey(key) {
      if (qError) qError.hidden = true;
      if (key === 'C') {
        rawExpr = '';
      } else if (key === 'BACK') {
        rawExpr = rawExpr.slice(0, -1);
      } else if (key === '=') {
        var res = evalCalc(rawExpr);
        if (res.valid) rawExpr = String(res.rupiah);
      } else if (key === '+' || key === '-' || key === '*' || key === '/') {
        if (!rawExpr) return;
        if (/[+\-*/]$/.test(rawExpr)) {
          rawExpr = rawExpr.slice(0, -1) + key;
        } else {
          rawExpr += key;
        }
      } else if (/^\d+$/.test(key)) {
        var lastNum = rawExpr.split(/[+\-*/]/).pop() || '';
        if (lastNum === '0') {
          if (key === '0' || key === '00' || key === '000') return;
          rawExpr = rawExpr.slice(0, -1) + key;
        } else if (lastNum.length + key.length <= 12) {
          if (!rawExpr && (key === '00' || key === '000')) return;
          rawExpr += key;
        }
      }
      renderCalc();
    }

    function setQuickKind(kind) {
      if (!qKindInput) return;
      qKindInput.value = kind;
      document.querySelectorAll('[data-q-kind]').forEach(function (tab) {
        tab.classList.toggle('is-active', tab.getAttribute('data-q-kind') === kind);
      });
      var isTransfer = kind === 'transfer';
      if (qKatField) qKatField.hidden = isTransfer;
      if (qTujuanField) qTujuanField.hidden = !isTransfer;
      if (qTujuanSelect) qTujuanSelect.required = isTransfer;
      if (qRecentWrap) qRecentWrap.hidden = isTransfer;

      document.querySelectorAll('.q-cat-pick .cat-pick-chip').forEach(function (lab) {
        var k = lab.getAttribute('data-q-kind-label');
        if (k) lab.hidden = (k !== kind);
      });
      var checkedKat = document.querySelector('.q-cat-pick input[name="kategori_id"]:checked');
      if (checkedKat && checkedKat.closest('.cat-pick-chip').hidden) setQKat('');
      document.querySelectorAll('[data-q-cat-chip]').forEach(function (chip) {
        var ck = chip.getAttribute('data-q-cat-kind');
        chip.hidden = isTransfer || (ck && ck !== kind);
        chip.classList.toggle('is-active', qKatValue() === chip.getAttribute('data-q-cat-chip'));
      });
    }

    function lockScroll(on) { document.documentElement.classList.toggle('lock-scroll', on); }

    function openQuickModal(presetDate) {
      if (!qModal) return;
      setMenu(false);
      rawExpr = '';
      renderCalc();
      if (qCatatan) qCatatan.value = '';
      if (qError) qError.hidden = true;
      if (qTanggal) {
        qTanggal.value = presetDate || qTanggal.getAttribute('data-default-today') || qTanggal.value;
      }
      isiRefKeys(qModal);
      setQuickKind('pengeluaran');
      qModal.hidden = false;
      lockScroll(true);
      var qSheet = qModal.querySelector('.modal-sheet');
      if (qSheet) { qSheet.scrollLeft = 0; qSheet.scrollTop = 0; }
      qModal.setAttribute('aria-hidden', 'false');
      requestAnimationFrame(function () { qModal.classList.add('is-open'); });
    }

    function closeQuickModal() {
      if (!qModal || qModal.hidden) return;
      if (stopQuickVoice) stopQuickVoice();
      qModal.classList.remove('is-open');
      qModal.setAttribute('aria-hidden', 'true');
      setTimeout(function () { qModal.hidden = true; lockScroll(false); }, 180);
    }

    document.querySelectorAll('[data-quick-open]').forEach(function (btn) {
      btn.addEventListener('click', function (ev) {
        ev.preventDefault();
        openQuickModal(btn.getAttribute('data-quick-date'));
      });
    });
    document.querySelectorAll('[data-quick-close]').forEach(function (btn) {
      btn.addEventListener('click', closeQuickModal);
    });
    if (qModal) {
      qModal.addEventListener('click', function (ev) {
        if (ev.target === qModal) closeQuickModal();
      });
    }

    document.querySelectorAll('[data-q-kind]').forEach(function (tab) {
      tab.addEventListener('click', function () {
        setQuickKind(tab.getAttribute('data-q-kind'));
      });
    });

    document.querySelectorAll('[data-np]').forEach(function (btn) {
      btn.addEventListener('click', function () {
        pushCalcKey(btn.getAttribute('data-np'));
      });
    });

    document.querySelectorAll('[data-q-cat-chip]').forEach(function (chip) {
      chip.addEventListener('click', function () {
        var id = chip.getAttribute('data-q-cat-chip');
        setQKat(qKatValue() === id ? '' : id);
      });
    });
    document.querySelectorAll('.q-cat-pick input[name="kategori_id"]').forEach(function (radio) {
      radio.addEventListener('change', function () {
        document.querySelectorAll('[data-q-cat-chip]').forEach(function (c) {
          c.classList.toggle('is-active', qKatValue() === c.getAttribute('data-q-cat-chip'));
        });
      });
    });

    /* ---------- Tahap 3: Input Kalimat Pintar, Dikte Suara & Scan Struk ---------- */
    var qSmartText = document.getElementById('q-smart-text');
    var qSmartBtn = document.getElementById('q-smart-btn');
    var qVoiceBtn = document.getElementById('q-voice-btn');
    var qReceiptInput = document.getElementById('q-receipt-input');
    var qAkunSelect = document.getElementById('q-akun');

    function applyDraftToQuick(d) {
      if (!d) return;
      if (d.kind) setQuickKind(d.kind);
      if (d.jumlah_rupiah && Number(d.jumlah_rupiah) > 0) {
        rawExpr = String(Math.round(Number(d.jumlah_rupiah)));
        renderCalc();
      }
      if (qAkunSelect && d.akun_id) qAkunSelect.value = String(d.akun_id);
      if (qTujuanSelect && d.akun_tujuan_id) qTujuanSelect.value = String(d.akun_tujuan_id);
      setQKat(d.kategori_id || '');
      if (qTanggal && d.tanggal) qTanggal.value = d.tanggal;
      if (qCatatan && d.catatan) qCatatan.value = d.catatan;
      if (qError) qError.hidden = true;
    }

    function runSmartParse() {
      if (!qSmartText) return;
      var teks = qSmartText.value.trim();
      if (!teks) return;
      if (qSmartBtn) { qSmartBtn.disabled = true; qSmartBtn.textContent = '...'; }
      fetch('/ai/parse', {
        method: 'POST',
        headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
        body: new URLSearchParams({ teks: teks }).toString(),
        credentials: 'same-origin'
      })
        .then(function (r) { return r.json(); })
        .then(function (res) {
          if (res && res.ok && res.draft) {
            applyDraftToQuick(res.draft);
            showToast('Draf terisi otomatis · silakan simpan');
          } else if (qError) {
            qError.textContent = (res && res.error) ? res.error : 'Gagal mengurai kalimat.';
            qError.hidden = false;
          }
        })
        .catch(function () {
          if (qError) { qError.textContent = 'Gagal menghubungi parser.'; qError.hidden = false; }
        })
        .finally(function () { if (qSmartBtn) { qSmartBtn.disabled = false; qSmartBtn.textContent = 'Isi'; } });
    }

    if (qSmartBtn) qSmartBtn.addEventListener('click', runSmartParse);
    if (qSmartText) {
      qSmartText.addEventListener('keydown', function (ev) {
        if (ev.key === 'Enter') {
          ev.preventDefault();
          ev.stopPropagation();
          runSmartParse();
        }
      });
    }

    var preferServerMic = !(window.SpeechRecognition || window.webkitSpeechRecognition);
    if (navigator.brave && typeof navigator.brave.isBrave === 'function') {
      navigator.brave.isBrave().then(function (ok) {
        if (ok) preferServerMic = true;
      }).catch(function () {});
    }

    function blobToDataUrl(blob) {
      return new Promise(function (resolve, reject) {
        var fr = new FileReader();
        fr.onload = function () { resolve(fr.result); };
        fr.onerror = reject;
        fr.readAsDataURL(blob);
      });
    }

    function encodeWav16k(blob) {
      var AC = window.AudioContext || window.webkitAudioContext;
      if (!AC || !blob.arrayBuffer) return blobToDataUrl(blob);
      var ctx = null;
      return blob.arrayBuffer().then(function (ab) {
        ctx = new AC();
        return ctx.decodeAudioData(ab);
      }).then(function (audioBuf) {
        var chCount = audioBuf.numberOfChannels || 1;
        var srcLen = audioBuf.length;
        var srcRate = audioBuf.sampleRate || 16000;
        var mono = new Float32Array(srcLen);
        for (var c = 0; c < chCount; c++) {
          var data = audioBuf.getChannelData(c);
          for (var i = 0; i < srcLen; i++) mono[i] += data[i] / chCount;
        }
        var targetRate = 16000;
        var ratio = srcRate / targetRate;
        var outLen = Math.max(1, Math.round(srcLen / ratio));
        var pcm = new Int16Array(outLen);
        for (var j = 0; j < outLen; j++) {
          var pos = j * ratio;
          var idx = Math.floor(pos);
          var frac = pos - idx;
          var s0 = mono[idx] || 0;
          var s1 = mono[Math.min(idx + 1, srcLen - 1)] || 0;
          var s = Math.max(-1, Math.min(1, s0 + (s1 - s0) * frac));
          pcm[j] = s < 0 ? Math.round(s * 0x8000) : Math.round(s * 0x7fff);
        }
        var wav = new ArrayBuffer(44 + pcm.length * 2);
        var v = new DataView(wav);
        function str(off, s) { for (var k = 0; k < s.length; k++) v.setUint8(off + k, s.charCodeAt(k)); }
        str(0, 'RIFF');
        v.setUint32(4, 36 + pcm.length * 2, true);
        str(8, 'WAVE');
        str(12, 'fmt ');
        v.setUint32(16, 16, true);
        v.setUint16(20, 1, true);
        v.setUint16(22, 1, true);
        v.setUint32(24, targetRate, true);
        v.setUint32(28, targetRate * 2, true);
        v.setUint16(32, 2, true);
        v.setUint16(34, 16, true);
        str(36, 'data');
        v.setUint32(40, pcm.length * 2, true);
        for (var m = 0; m < pcm.length; m++) v.setInt16(44 + m * 2, pcm[m], true);
        if (ctx && ctx.close) { try { ctx.close(); } catch (e) {} }
        return blobToDataUrl(new Blob([wav], { type: 'audio/wav' }));
      }).catch(function () {
        if (ctx && ctx.close) { try { ctx.close(); } catch (e) {} }
        return blobToDataUrl(blob);
      });
    }

    function bindSpeechButton(btn, opts) {
      if (!btn) return null;
      var onInterim = opts.onInterim || function () {};
      var onFinal = opts.onFinal || function () {};
      var SR = window.SpeechRecognition || window.webkitSpeechRecognition;

      var rec = null;
      var recorder = null;
      var stream = null;
      var maxTimer = null;
      var busy = false;
      var userStopped = false;

      function setListening(on) {
        btn.classList.toggle('is-listening', on);
        btn.setAttribute('aria-pressed', on ? 'true' : 'false');
        btn.setAttribute('title', on ? 'Ketuk untuk berhenti merekam' : 'Dikte suara');
      }

      function stopStream() {
        if (maxTimer) { clearTimeout(maxTimer); maxTimer = null; }
        if (stream) {
          stream.getTracks().forEach(function (t) { try { t.stop(); } catch (e) {} });
          stream = null;
        }
      }

      function stopAny() {
        userStopped = true;
        if (rec) {
          try { rec.stop(); } catch (e) { setListening(false); rec = null; }
        }
        if (recorder && recorder.state !== 'inactive') {
          try { recorder.stop(); } catch (e) { stopStream(); setListening(false); recorder = null; }
        }
      }

      function startRecorder() {
        if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia || !window.MediaRecorder) {
          showToast('Browser ini belum mendukung rekaman mikrofon (butuh HTTPS & izin mic).', true);
          return;
        }
        userStopped = false;
        navigator.mediaDevices.getUserMedia({ audio: true })
          .then(function (st) {
            stream = st;
            var mime = '';
            ['audio/webm;codecs=opus', 'audio/webm', 'audio/mp4', 'audio/ogg;codecs=opus'].some(function (t) {
              if (MediaRecorder.isTypeSupported && MediaRecorder.isTypeSupported(t)) { mime = t; return true; }
              return false;
            });
            var chunks = [];
            var startedAt = Date.now();
            recorder = mime ? new MediaRecorder(st, { mimeType: mime }) : new MediaRecorder(st);
            recorder.ondataavailable = function (ev) {
              if (ev.data && ev.data.size > 0) chunks.push(ev.data);
            };
            recorder.onerror = function () {
              stopStream();
              setListening(false);
              recorder = null;
              showToast('Rekaman suara terhenti karena error mikrofon.', true);
            };
            recorder.onstop = function () {
              var elapsed = Date.now() - startedAt;
              var recMime = (recorder && recorder.mimeType) || mime || 'audio/webm';
              stopStream();
              setListening(false);
              recorder = null;
              if (chunks.length === 0 || elapsed < 350) {
                showToast('Rekaman terlalu singkat. Bicara dulu, lalu ketuk mic untuk selesai.', true);
                return;
              }
              busy = true;
              btn.disabled = true;
              btn.classList.add('is-busy');
              showToast('Mengubah suara jadi teks...');
              var blob = new Blob(chunks, { type: recMime });
              encodeWav16k(blob)
                .then(function (dataUrl) {
                  return fetch('/ai/transcribe', {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
                    body: new URLSearchParams({ audio_data: dataUrl }).toString(),
                    credentials: 'same-origin'
                  });
                })
                .then(function (r) { return r.json(); })
                .then(function (res) {
                  if (res && res.ok && res.text) {
                    onFinal(res.text);
                    showToast('Suara terbaca');
                  } else {
                    showToast((res && res.error) ? res.error : 'Suara belum terbaca, coba lagi.', true);
                  }
                })
                .catch(function () {
                  showToast('Gagal mengirim rekaman suara ke server AI.', true);
                })
                .finally(function () {
                  busy = false;
                  btn.disabled = false;
                  btn.classList.remove('is-busy');
                });
            };
            recorder.start();
            setListening(true);
            showToast('Merekam suara... ketuk mic lagi untuk selesai');
            maxTimer = setTimeout(function () {
              if (recorder && recorder.state !== 'inactive') recorder.stop();
            }, 20000);
          })
          .catch(function (err) {
            stopStream();
            setListening(false);
            var name = err && err.name ? err.name : '';
            if (name === 'NotAllowedError' || name === 'PermissionDeniedError') {
              showToast('Izin mikrofon ditolak. Aktifkan izin mic di browser.', true);
            } else if (name === 'NotFoundError' || name === 'DevicesNotFoundError') {
              showToast('Mikrofon tidak ditemukan di perangkat ini.', true);
            } else {
              showToast('Tidak bisa mengakses mikrofon. Pastikan dibuka lewat HTTPS.', true);
            }
          });
      }

      function startWebSpeech() {
        userStopped = false;
        var finalText = '';
        var latestText = '';
        var switched = false;
        rec = new SR();
        rec.lang = 'id-ID';
        rec.interimResults = true;
        rec.continuous = false;
        rec.maxAlternatives = 1;
        setListening(true);

        rec.onresult = function (ev) {
          var combined = '';
          var finals = '';
          for (var i = 0; i < ev.results.length; i++) {
            var part = ev.results[i] && ev.results[i][0] ? ev.results[i][0].transcript : '';
            combined += part;
            if (ev.results[i].isFinal) finals += part;
          }
          latestText = combined.trim();
          if (finals.trim()) finalText = finals.trim();
          if (latestText) onInterim(latestText);
        };

        rec.onerror = function (ev) {
          var code = (ev && ev.error) ? ev.error : '';
          if (code === 'aborted' && userStopped) return;
          if (code === 'network' || code === 'service-not-allowed') {
            preferServerMic = true;
            switched = true;
            try { rec.abort(); } catch (e) {}
            rec = null;
            setListening(false);
            startRecorder();
            return;
          }
          if (code === 'not-allowed') {
            showToast('Izin mikrofon ditolak. Aktifkan izin mic di pengaturan browser.', true);
          } else if (code === 'audio-capture') {
            showToast('Mikrofon tidak terdeteksi di perangkat ini.', true);
          } else if (code === 'no-speech') {
            showToast('Tidak ada suara terdeteksi, coba bicara lebih dekat.', true);
          } else {
            showToast('Suara tidak terdengar jelas, coba lagi.', true);
          }
        };

        rec.onend = function () {
          setListening(false);
          rec = null;
          if (switched) return;
          var txt = (finalText || latestText).trim();
          if (txt) onFinal(txt);
        };

        try {
          rec.start();
        } catch (e) {
          setListening(false);
          rec = null;
          preferServerMic = true;
          startRecorder();
        }
      }

      btn.addEventListener('click', function () {
        if (busy) return;
        if (rec || (recorder && recorder.state !== 'inactive')) {
          stopAny();
          return;
        }
        if (preferServerMic || !SR) startRecorder();
        else startWebSpeech();
      });

      return stopAny;
    }

    var stopQuickVoice = bindSpeechButton(qVoiceBtn, {
      onInterim: function (txt) {
        if (qSmartText) qSmartText.value = txt;
      },
      onFinal: function (txt) {
        if (qSmartText) {
          qSmartText.value = txt;
          runSmartParse();
        }
      }
    });

    function compressImageFile(file, cb) {
      var reader = new FileReader();
      reader.onload = function (e) {
        var img = new Image();
        img.onload = function () {
          var maxDim = 1024;
          var w = img.width;
          var h = img.height;
          if (w > maxDim || h > maxDim) {
            if (w >= h) { h = Math.round(h * maxDim / w); w = maxDim; }
            else { w = Math.round(w * maxDim / h); h = maxDim; }
          }
          var canvas = document.createElement('canvas');
          canvas.width = w;
          canvas.height = h;
          var ctx = canvas.getContext('2d');
          ctx.drawImage(img, 0, 0, w, h);
          cb(canvas.toDataURL('image/jpeg', 0.78));
        };
        img.src = e.target.result;
      };
      reader.readAsDataURL(file);
    }

    if (qReceiptInput) {
      qReceiptInput.addEventListener('change', function () {
        var file = qReceiptInput.files && qReceiptInput.files[0];
        if (!file) return;
        showToast('Memindai foto struk...');
        compressImageFile(file, function (dataUrl) {
          fetch('/ai/receipt', {
            method: 'POST',
            headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
            body: new URLSearchParams({ image_data: dataUrl }).toString(),
            credentials: 'same-origin'
          })
            .then(function (r) { return r.json(); })
            .then(function (res) {
              if (res && res.ok && res.draft) {
                applyDraftToQuick(res.draft);
                showToast('Struk terbaca · silakan periksa & simpan');
              } else if (qError) {
                qError.textContent = (res && res.error) ? res.error : 'Struk belum terbaca.';
                qError.hidden = false;
              }
            })
            .catch(function () {
              if (qError) { qError.textContent = 'Gagal mengirim foto struk.'; qError.hidden = false; }
            })
            .finally(function () { qReceiptInput.value = ''; });
        });
      });
    }

    /* Halaman Kocek AI (/ai) & Preset Pengaturan AI */
    var aiThread = document.getElementById('ai-thread');
    if (aiThread) aiThread.scrollTop = aiThread.scrollHeight;
    var aiChatInput = document.getElementById('ai-chat-input');
    var aiChatForm = document.getElementById('ai-chat-form');
    var aiVoiceBtn = document.getElementById('ai-voice-btn');
    bindSpeechButton(aiVoiceBtn, {
      onInterim: function (txt) {
        if (aiChatInput) aiChatInput.value = txt;
      },
      onFinal: function (txt) {
        if (aiChatInput) { aiChatInput.value = txt; aiChatInput.focus(); }
      }
    });
    document.querySelectorAll('[data-ai-prompt]').forEach(function (chip) {
      chip.addEventListener('click', function () {
        if (!aiChatInput || !aiChatForm) return;
        aiChatInput.value = chip.getAttribute('data-ai-prompt');
        aiChatForm.requestSubmit();
      });
    });
    if (aiChatForm && aiThread && aiChatInput) {
      aiChatForm.addEventListener('submit', function (ev) {
        ev.preventDefault();
        var pesan = aiChatInput.value.trim();
        if (!pesan) return;

        var btn = aiChatForm.querySelector('button[type="submit"]');
        var btnSpan = btn ? btn.querySelector('span') : null;
        if (btn) btn.disabled = true;
        if (btnSpan) btnSpan.textContent = 'Mengirim...';

        var body = new URLSearchParams(new FormData(aiChatForm)).toString();
        isiRefKeys(aiChatForm);

        var welcome = aiThread.querySelector('.ai-welcome');
        if (welcome) welcome.remove();

        var userRow = document.createElement('div');
        userRow.className = 'ai-msg ai-msg-user';
        var userBubble = document.createElement('div');
        userBubble.className = 'ai-bubble';
        var userText = document.createElement('p');
        userText.className = 'ai-text';
        userText.textContent = pesan;
        userBubble.appendChild(userText);
        userRow.appendChild(userBubble);
        aiThread.appendChild(userRow);

        var typingRow = document.createElement('div');
        typingRow.className = 'ai-msg ai-msg-bot ai-typing';
        typingRow.innerHTML = '<div class="ai-bubble"><p class="ai-text">Kocek AI sedang memproses...</p></div>';
        aiThread.appendChild(typingRow);
        aiThread.scrollTop = aiThread.scrollHeight;
        aiChatInput.value = '';

        fetch(aiChatForm.action, {
          method: 'POST',
          headers: {
            'Content-Type': 'application/x-www-form-urlencoded',
            'Accept': 'application/json'
          },
          body: body,
          credentials: 'same-origin'
        })
          .then(function (r) { return r.json(); })
          .then(function (res) {
            typingRow.remove();
            if (res && res.ok && res.html) {
              var tmp = document.createElement('div');
              tmp.innerHTML = res.html;
              var node = tmp.firstElementChild;
              if (node) {
                aiThread.appendChild(node);
                applyPrivacy(isPrivOn());
              }
              aiThread.scrollTop = aiThread.scrollHeight;
            } else {
              userRow.remove();
              aiChatInput.value = pesan;
              showToast((res && res.error) ? res.error : 'Gagal memproses pesan AI.', true);
            }
          })
          .catch(function () {
            typingRow.remove();
            userRow.remove();
            aiChatInput.value = pesan;
            showToast('Koneksi ke Kocek AI terputus. Coba kirim ulang.', true);
          })
          .finally(function () {
            if (btn) btn.disabled = false;
            if (btnSpan) btnSpan.textContent = 'Kirim';
            aiChatInput.focus();
          });
      });

      aiThread.addEventListener('submit', function (ev) {
        var form = ev.target && ev.target.closest ? ev.target.closest('form[data-ai-confirm]') : null;
        if (!form) return;
        ev.preventDefault();
        var btn = form.querySelector('button[type="submit"]');
        var btnSpan = btn ? btn.querySelector('span') : null;
        var origLabel = btnSpan ? btnSpan.textContent : '';
        if (btn) btn.disabled = true;
        if (btnSpan) btnSpan.textContent = 'Menyimpan...';

        var body = new URLSearchParams(new FormData(form)).toString();
        fetch(form.action, {
          method: 'POST',
          headers: {
            'Content-Type': 'application/x-www-form-urlencoded',
            'Accept': 'application/json'
          },
          body: body,
          credentials: 'same-origin'
        })
          .then(function (r) { return r.json(); })
          .then(function (res) {
            if (res && res.ok && res.html) {
              var msgRow = form.closest('.ai-msg');
              var tmp = document.createElement('div');
              tmp.innerHTML = res.html;
              var updated = tmp.firstElementChild;
              if (msgRow && updated) {
                msgRow.replaceWith(updated);
                applyPrivacy(isPrivOn());
              }
              showToast(res.message || 'Draf berhasil disimpan.');
            } else {
              if (btn) btn.disabled = false;
              if (btnSpan) btnSpan.textContent = origLabel;
              showToast((res && res.error) ? res.error : 'Gagal menyimpan draf.', true);
            }
          })
          .catch(function () {
            if (btn) btn.disabled = false;
            if (btnSpan) btnSpan.textContent = origLabel;
            showToast('Koneksi terputus saat menyimpan draf.', true);
          });
      });
    }

    document.querySelectorAll('[data-ai-preset-url]').forEach(function (btn) {
      btn.addEventListener('click', function () {
        var urlEl = document.getElementById('ai_base_url');
        var modEl = document.getElementById('ai_model');
        if (urlEl) urlEl.value = btn.getAttribute('data-ai-preset-url');
        if (modEl) modEl.value = btn.getAttribute('data-ai-preset-model');
        document.querySelectorAll('[data-ai-preset-url]').forEach(function (b) { b.classList.remove('is-active'); });
        btn.classList.add('is-active');
        showToast('Preset terisi · klik Simpan konfigurasi AI');
      });
    });

    /* Tahap 4 & 5: URL Webhook, Link Undangan Couple, current-path switcher, & tombol Salin */
    document.querySelectorAll('[data-current-path]').forEach(function (el) {
      el.value = window.location.pathname + window.location.search;
    });
    var cpInv = document.getElementById('cp-invite-link');
    if (cpInv && cpInv.getAttribute('data-invite-code')) {
      cpInv.value = window.location.origin + '/auth/register?kode=' + cpInv.getAttribute('data-invite-code');
    }
    var whInput = document.getElementById('wh-full-url');
    if (whInput && whInput.getAttribute('data-wh-token')) {
      whInput.value = window.location.origin + '/api/webhook/ingest?token=' + whInput.getAttribute('data-wh-token');
    }
    document.querySelectorAll('[data-copy-target]').forEach(function (btn) {
      btn.addEventListener('click', function () {
        var target = document.getElementById(btn.getAttribute('data-copy-target'));
        if (!target) return;
        if (navigator.clipboard && navigator.clipboard.writeText) {
          navigator.clipboard.writeText(target.value).then(function () {
            showToast('Tautan berhasil disalin');
          });
        } else {
          target.select();
          document.execCommand('copy');
          showToast('Tautan berhasil disalin');
        }
      });
    });

    var aiPingBtn = document.getElementById('ai-ping-btn');
    var aiPingStatus = document.getElementById('ai-ping-status');
    if (aiPingBtn && aiPingStatus) {
      aiPingBtn.addEventListener('click', function () {
        aiPingBtn.disabled = true;
        aiPingStatus.hidden = false;
        aiPingStatus.className = 'hint';
        aiPingStatus.textContent = 'Menghubungi endpoint AI...';
        fetch('/ai/ping', { method: 'POST', credentials: 'same-origin' })
          .then(function (r) { return r.json(); })
          .then(function (res) {
            if (res && res.ok) {
              aiPingStatus.className = 'hint text-lime';
              aiPingStatus.textContent = 'Terhubung (' + res.model + '): ' + res.reply;
            } else {
              aiPingStatus.className = 'hint hint-warn';
              aiPingStatus.textContent = (res && res.error) ? res.error : 'Koneksi gagal.';
            }
          })
          .catch(function () {
            aiPingStatus.className = 'hint hint-warn';
            aiPingStatus.textContent = 'Koneksi gagal.';
          })
          .finally(function () { aiPingBtn.disabled = false; });
      });
    }

    if (qForm) {
      qForm.addEventListener('submit', function (ev) {
        ev.preventDefault();
        var res = evalCalc(rawExpr);
        if (!res.valid || res.rupiah <= 0) {
          if (qError) {
            qError.textContent = 'Masukkan nominal lebih dari Rp 0.';
            qError.hidden = false;
          }
          return;
        }
        qCentsInput.value = String(res.rupiah) + '00';

        var endpoint = qForm.getAttribute('data-quick-endpoint') || '/transaksi/quick';
        var body = new URLSearchParams(new FormData(qForm));
        var qSubmitSpan = qSubmit ? qSubmit.querySelector('span') : null;
        if (qSubmit) qSubmit.disabled = true;
        if (qSubmitSpan) qSubmitSpan.textContent = 'Menyimpan...';

        fetch(endpoint, {
          method: 'POST',
          headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
          body: body.toString(),
          credentials: 'same-origin'
        })
          .then(function (r) { return r.json(); })
          .then(function (data) {
            if (!data || !data.ok) {
              if (qError) {
                qError.textContent = (data && data.error) ? data.error : 'Gagal menyimpan transaksi.';
                qError.hidden = false;
              }
              return;
            }
            if (data.saldo_rupiah) {
              document.querySelectorAll('[data-live-saldo]').forEach(function (el) {
                el.setAttribute('data-priv-raw', data.saldo_rupiah);
                if (!isPrivOn()) el.textContent = data.saldo_rupiah;
              });
            }
            closeQuickModal();
            showToast(isPrivOn() ? 'Transaksi tersimpan.' : (data.message || 'Transaksi tersimpan.'));
            var p = window.location.pathname;
            if (p === '/' || p === '/transaksi' || p === '/kalender' || p.indexOf('/akun') === 0 || p === '/budget' || p === '/laporan') {
              setTimeout(function () { window.location.reload(); }, 380);
            }
          })
          .catch(function () {
            if (qError) {
              qError.textContent = 'Koneksi terputus. Coba simpan ulang.';
              qError.hidden = false;
            }
          })
          .finally(function () {
            if (qSubmit) qSubmit.disabled = false;
            if (qSubmitSpan) qSubmitSpan.textContent = 'Simpan transaksi';
          });
      });
    }

    /* ============================================================
       MODAL EDIT TRANSAKSI
       ============================================================ */
    var eModal = document.getElementById('edit-tx-modal');
    var eForm = document.getElementById('edit-tx-form');
    var eKind = document.getElementById('e-kind');
    var eTanggal = document.getElementById('e-tanggal');
    var eJumlah = document.getElementById('e-jumlah');
    var eJumlahCents = document.getElementById('e-jumlah-cents');
    var eAkun = document.getElementById('e-akun');
    var eTujuanWrap = document.getElementById('e-tujuan-wrap');
    var eTujuan = document.getElementById('e-tujuan');
    var eKatWrap = document.getElementById('e-kat-wrap');
    function setEditKategori(id) {
      document.querySelectorAll('#e-kat-wrap input[name="kategori_id"]').forEach(function (r) { r.checked = r.value === String(id || ''); });
    }
    var eCatatan = document.getElementById('e-catatan');
    var eReturn = document.getElementById('e-return-to');

    function syncEditKind() {
      if (!eKind) return;
      var isTransfer = eKind.value === 'transfer';
      if (eTujuanWrap) eTujuanWrap.hidden = !isTransfer;
      if (eTujuan) eTujuan.required = isTransfer;
      if (eKatWrap) eKatWrap.hidden = isTransfer;
    }
    if (eKind) eKind.addEventListener('change', syncEditKind);

    function openEditTx(btn) {
      if (!eModal || !eForm) return;
      var id = btn.getAttribute('data-id');
      var centsVal = Number(btn.getAttribute('data-cents') || '0');
      var rpVal = Math.round(centsVal / 100);
      eForm.setAttribute('action', '/transaksi/' + id + '/edit');
      if (eKind) eKind.value = btn.getAttribute('data-kind') || 'pengeluaran';
      if (eTanggal) eTanggal.value = btn.getAttribute('data-tanggal') || '';
      if (eJumlah) eJumlah.value = formatIdInt(rpVal);
      if (eJumlahCents) eJumlahCents.value = String(centsVal);
      if (eAkun) eAkun.value = btn.getAttribute('data-akun') || '';
      if (eTujuan) eTujuan.value = btn.getAttribute('data-tujuan') || '';
      setEditKategori(btn.getAttribute('data-kategori') || '');
      if (eCatatan) eCatatan.value = btn.getAttribute('data-catatan') || '';
      if (eReturn) eReturn.value = btn.getAttribute('data-return') || '/transaksi';
      syncEditKind();
      isiRefKeys(eModal);
      eModal.hidden = false;
      lockScroll(true);
      var eSheet = eModal.querySelector('.modal-sheet');
      if (eSheet) { eSheet.scrollLeft = 0; eSheet.scrollTop = 0; }
      eModal.setAttribute('aria-hidden', 'false');
      requestAnimationFrame(function () { eModal.classList.add('is-open'); });
    }

    function closeEditTx() {
      if (!eModal || eModal.hidden) return;
      eModal.classList.remove('is-open');
      eModal.setAttribute('aria-hidden', 'true');
      setTimeout(function () { eModal.hidden = true; lockScroll(false); }, 180);
    }

    document.querySelectorAll('[data-tx-edit]').forEach(function (btn) {
      btn.addEventListener('click', function () { openEditTx(btn); });
    });
    document.querySelectorAll('[data-edit-tx-close]').forEach(function (btn) {
      btn.addEventListener('click', closeEditTx);
    });
    if (eModal) {
      eModal.addEventListener('click', function (ev) {
        if (ev.target === eModal) closeEditTx();
      });
    }

    /* Pintasan keyboard global (N untuk Catat Kilat, angka/operator saat modal terbuka, Escape menutup). */
    document.addEventListener('keydown', function (e) {
      var tag = e.target && e.target.tagName ? e.target.tagName.toLowerCase() : '';
      var inField = tag === 'input' || tag === 'textarea' || tag === 'select' || (e.target && e.target.isContentEditable);

      if (e.key === 'Escape') {
        setMenu(false);
        closeQuickModal();
        closeEditTx();
        return;
      }

      if (qModal && !qModal.hidden) {
        if (!inField || e.target === qExprInput) {
          if (/^\d$/.test(e.key)) { e.preventDefault(); pushCalcKey(e.key); }
          else if (e.key === '+' || e.key === '-' || e.key === '*' || e.key === '/') { e.preventDefault(); pushCalcKey(e.key); }
          else if (e.key === 'Backspace') { e.preventDefault(); pushCalcKey('BACK'); }
          else if (e.key === 'Delete') { e.preventDefault(); pushCalcKey('C'); }
          else if (e.key === '=') { e.preventDefault(); pushCalcKey('='); }
          else if (e.key === 'Enter') {
            e.preventDefault();
            var check = evalCalc(rawExpr);
            if (check.hasOp) pushCalcKey('=');
            else if (qForm) qForm.requestSubmit();
          }
        }
        return;
      }

      if (!inField && !e.ctrlKey && !e.metaKey && !e.altKey && (e.key === 'n' || e.key === 'N')) {
        e.preventDefault();
        openQuickModal();
      }
    });
  });
})();
