/* Kocek: kunci idempotensi, sinkron cents, menu mobile, dan PWA. Tanpa framework. */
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

  function isiRefKeys() {
    document.querySelectorAll('[data-ref-key]').forEach(function (el) {
      el.value = buatUuid();
    });
  }

  siap(function () {
    isiRefKeys();

    /* Segarkan kunci saat kembali lewat cache browser. */
    window.addEventListener('pageshow', function (ev) {
      if (ev.persisted) isiRefKeys();
    });

    /* Input rupiah: sinkron ke field cents tersembunyi. */
    document.querySelectorAll('[data-money]').forEach(function (input) {
      var hidden = document.getElementById(input.getAttribute('data-money'));
      if (!hidden) return;

      function sinkron() { hidden.value = cents(input.value); }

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

    /* Transaksi: buka dan wajibkan akun tujuan saat jenis transfer. */
    var kindSel = document.getElementById('kind');
    var transferDetails = document.getElementById('transfer-details');
    var tujuanSel = document.getElementById('akun_tujuan_id');
    var jumlahLabel = document.querySelector('label[for="jumlah"]');
    var jumlahHint = document.getElementById('jumlah-hint');
    if (kindSel) {
      var sinkronJenis = function () {
        var isTransfer = kindSel.value === 'transfer';
        var isAdjust = kindSel.value === 'penyesuaian';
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
      kindSel.addEventListener('change', sinkronJenis);
      sinkronJenis();
    }

    /* Menu drawer mobile. */
    var sidebar = document.getElementById('app-sidebar');
    var backdrop = document.getElementById('sidebar-backdrop');
    var toggleBtn = document.querySelector('[data-menu-toggle]');
    var closeBtn = document.querySelector('[data-menu-close]');
    function setMenu(open) {
      if (!sidebar || !backdrop) return;
      sidebar.classList.toggle('is-open', open);
      backdrop.classList.toggle('is-open', open);
      if (toggleBtn) toggleBtn.setAttribute('aria-expanded', open ? 'true' : 'false');
    }
    if (toggleBtn) toggleBtn.addEventListener('click', function () { setMenu(true); });
    if (closeBtn) closeBtn.addEventListener('click', function () { setMenu(false); });
    if (backdrop) backdrop.addEventListener('click', function () { setMenu(false); });
    document.addEventListener('keydown', function (e) {
      if (e.key === 'Escape') setMenu(false);
    });
  });
})();
