/* VoxStage 2.0: Vocal Live Monitor & Studio FX Engine.
 * Allows hearing your own voice with studio/stage presence, compression, reverb and delay.
 */
(() => {
  'use strict';

  const STORAGE_KEY = 'voxstage-vocal-fx';
  const defaultSettings = {
    enabled: false,
    volume: 1.0,
    preset: 'stage',
    reverb: 0.35,
    delay: 0.16,
    deviceId: ''
  };

  let settings = { ...defaultSettings };
  try {
    const saved = JSON.parse(localStorage.getItem(STORAGE_KEY) || '{}');
    settings = { ...defaultSettings, ...saved };
  } catch {}

  function saveSettings() {
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(settings));
    } catch {}
  }

  const presets = {
    stage: {
      name: 'Palco ao Vivo',
      desc: 'Reverb de auditório com presença estéreo e eco sutil de palco.',
      reverb: 0.35,
      delay: 0.16,
      presence: 3.5,
      air: 2.0
    },
    studio: {
      name: 'Estúdio',
      desc: 'Acústica tratada com compressão quente e clareza vocal máxima.',
      reverb: 0.20,
      delay: 0.0,
      presence: 4.5,
      air: 2.5
    },
    karaoke: {
      name: 'Karaokê Show',
      desc: 'Reverb amplo e repetições marcadas no clássico estilo karaokê.',
      reverb: 0.50,
      delay: 0.32,
      presence: 2.5,
      air: 1.5
    },
    natural: {
      name: 'Voz Natural',
      desc: 'Monitor limpo com equalização suave, sem eco ou reverberação.',
      reverb: 0.0,
      delay: 0.0,
      presence: 1.0,
      air: 0.5
    }
  };

  let activeStream = null;
  let micSource = null;
  let inputGain = null;
  let highPass = null;
  let presenceEQ = null;
  let airShelf = null;
  let compressor = null;
  let dryGain = null;
  let reverbSend = null;
  let reverbNode = null;
  let reverbReturn = null;
  let delaySend = null;
  let delayNode = null;
  let delayFeedback = null;
  let delayFilter = null;
  let delayReturn = null;
  let masterGain = null;
  let limiter = null;
  let reverbBuffer = null;
  let isRunning = false;
  let isStarting = false;
  let cleanupTimer = 0;
  let isRemoteStream = false;
  let gateGain = null;
  let gateAnalyser = null;
  let gateTimer = null;
  let vocalLowPass = null;
  let antiHowl1 = null;
  let antiHowl2 = null;

  // Generate synthetic stereo studio/stage impulse response
  function buildReverbBuffer(ctx, duration = 2.2, decay = 2.5) {
    const rate = ctx.sampleRate;
    const length = Math.floor(rate * duration);
    const buffer = ctx.createBuffer(2, length, rate);
    const left = buffer.getChannelData(0);
    const right = buffer.getChannelData(1);

    let prevL = 0;
    let prevR = 0;
    for (let i = 0; i < length; i++) {
      const t = i / rate;
      const envelope = Math.exp(-t * (decay / (duration * 0.4)));
      const rawL = (Math.random() * 2 - 1) * envelope;
      const rawR = (Math.random() * 2 - 1) * envelope;
      // Lowpass damping over time simulates air/wall reflection absorption
      prevL = rawL * 0.72 + prevL * 0.28;
      prevR = rawR * 0.72 + prevR * 0.28;
      left[i] = prevL;
      right[i] = prevR;
    }
    return buffer;
  }

  function getAudioContext() {
    if (typeof window.VoxStageAudioContext !== 'undefined' && window.VoxStageAudioContext) return window.VoxStageAudioContext;
    if (typeof window.audioContext !== 'undefined' && window.audioContext) return window.audioContext;
    if (typeof audioContext !== 'undefined' && audioContext) return audioContext;
    try {
      window.VoxStageAudioContext = new (window.AudioContext || window.webkitAudioContext)({ latencyHint: 'interactive' });
      return window.VoxStageAudioContext;
    } catch {
      return null;
    }
  }

  async function startMonitoring(customStream = null) {
    if (isRunning || isStarting) return isRunning;
    if (cleanupTimer) { clearTimeout(cleanupTimer); cleanupTimer = 0; stopMonitoring(true); }
    isStarting = true;

    try {
      // Ensure audio engine
      if (typeof ensureAudioEngine === 'function') {
        try { await ensureAudioEngine(); } catch {}
      } else if (typeof window.ensureAudioEngine === 'function') {
        try { await window.ensureAudioEngine(); } catch {}
      }

      const ctx = getAudioContext();
      if (!ctx) {
        if (typeof toast === 'function') toast('Inicie uma música ou toque na tela para liberar o áudio.');
        return false;
      }
      if (ctx.state === 'suspended') {
        try { await ctx.resume(); } catch {}
      }

      if (customStream) {
        activeStream = customStream;
        isRemoteStream = true;
      } else {
        isRemoteStream = false;
        try {
          const constraints = {
            audio: {
              deviceId: settings.deviceId ? { exact: settings.deviceId } : undefined,
              echoCancellation: false,
              noiseSuppression: false,
              autoGainControl: false
            },
            video: false
          };

          activeStream = await navigator.mediaDevices.getUserMedia(constraints);
        } catch (err) {
          console.warn('[VocalMonitor] Falha ao capturar microfone:', err);
          if (settings.deviceId) {
            try {
              activeStream = await navigator.mediaDevices.getUserMedia({ audio: true, video: false });
            } catch (e) {
              if (typeof toast === 'function') toast('Não foi possível acessar o microfone. Verifique as permissões.');
              return false;
            }
          } else {
            if (typeof toast === 'function') toast('Não foi possível acessar o microfone. Verifique as permissões.');
            return false;
          }
        }
      }

    try {
      // 1. Source, Noise Gate and Input Gain
      micSource = ctx.createMediaStreamSource(activeStream);

      gateAnalyser = ctx.createAnalyser();
      gateAnalyser.fftSize = 2048;
      gateAnalyser.smoothingTimeConstant = 0.25;

      gateGain = ctx.createGain();
      gateGain.gain.setValueAtTime(1.0, ctx.currentTime);

      inputGain = ctx.createGain();
      // Provide clean boost for remote phone mic streams
      inputGain.gain.setValueAtTime(isRemoteStream ? 1.35 : 1.0, ctx.currentTime);

      // 2. High-pass filter (cuts sub-rumble, table thumps and subwoofer acoustic loop: 115Hz for phone, 85Hz for PC mic)
      highPass = ctx.createBiquadFilter();
      highPass.type = 'highpass';
      highPass.frequency.setValueAtTime(isRemoteStream ? 115 : 85, ctx.currentTime);
      highPass.Q.setValueAtTime(0.8, ctx.currentTime);

      // 2.1 Vocal Low-pass filter (tames harsh ultrasonic whistles above air shelf without fighting airShelf)
      vocalLowPass = ctx.createBiquadFilter();
      vocalLowPass.type = 'lowpass';
      vocalLowPass.frequency.setValueAtTime(10500, ctx.currentTime);
      vocalLowPass.Q.setValueAtTime(0.7, ctx.currentTime);

      // 2.2 Active Anti-Howling Notch Filters (cuts sharp acoustic feedback spikes in danger zone 1.5-5.5kHz)
      antiHowl1 = ctx.createBiquadFilter();
      antiHowl1.type = 'notch';
      antiHowl1.frequency.setValueAtTime(20, ctx.currentTime); // parked initially
      antiHowl1.Q.setValueAtTime(18, ctx.currentTime);

      antiHowl2 = ctx.createBiquadFilter();
      antiHowl2.type = 'notch';
      antiHowl2.frequency.setValueAtTime(20, ctx.currentTime); // parked initially
      antiHowl2.Q.setValueAtTime(18, ctx.currentTime);

      // 3. Presence EQ (enhances speech intelligibility and vocal body; softened for phone to prevent feedback)
      presenceEQ = ctx.createBiquadFilter();
      presenceEQ.type = 'peaking';
      presenceEQ.frequency.setValueAtTime(3200, ctx.currentTime);
      presenceEQ.Q.setValueAtTime(1.1, ctx.currentTime);
      const targetPresence = isRemoteStream ? Math.min(2.0, presets[settings.preset]?.presence ?? 2.0) : (presets[settings.preset]?.presence ?? 3.5);
      presenceEQ.gain.setValueAtTime(targetPresence, ctx.currentTime);

      // 4. Air shelf (adds smooth studio polish; softened for phone to prevent feedback)
      airShelf = ctx.createBiquadFilter();
      airShelf.type = 'highshelf';
      airShelf.frequency.setValueAtTime(7500, ctx.currentTime);
      const targetAir = isRemoteStream ? Math.min(1.5, presets[settings.preset]?.air ?? 1.5) : (presets[settings.preset]?.air ?? 2.0);
      airShelf.gain.setValueAtTime(targetAir, ctx.currentTime);

      // 5. Vocal dynamics compressor (evens out soft whispers vs loud belting)
      compressor = ctx.createDynamicsCompressor();
      compressor.threshold.setValueAtTime(-22, ctx.currentTime);
      compressor.knee.setValueAtTime(12, ctx.currentTime);
      compressor.ratio.setValueAtTime(3.5, ctx.currentTime);
      compressor.attack.setValueAtTime(0.005, ctx.currentTime);
      compressor.release.setValueAtTime(0.18, ctx.currentTime);

      // 6. Direct Dry Path
      dryGain = ctx.createGain();
      dryGain.gain.setValueAtTime(1.0, ctx.currentTime);

      // 7. Stereo Concert Reverb
      if (!reverbBuffer || reverbBuffer.sampleRate !== ctx.sampleRate) {
        reverbBuffer = buildReverbBuffer(ctx, 2.2, 2.4);
      }
      reverbNode = ctx.createConvolver();
      reverbNode.buffer = reverbBuffer;
      reverbSend = ctx.createGain();
      reverbSend.gain.setValueAtTime(settings.reverb, ctx.currentTime);
      reverbReturn = ctx.createGain();
      reverbReturn.gain.setValueAtTime(0.85, ctx.currentTime);

      // 8. Stage Delay / Echo
      delayNode = ctx.createDelay(1.0);
      delayNode.delayTime.setValueAtTime(0.145, ctx.currentTime);
      delayFeedback = ctx.createGain();
      delayFeedback.gain.setValueAtTime(0.24, ctx.currentTime);
      delayFilter = ctx.createBiquadFilter();
      delayFilter.type = 'lowpass';
      delayFilter.frequency.setValueAtTime(3400, ctx.currentTime);
      delaySend = ctx.createGain();
      delaySend.gain.setValueAtTime(settings.delay, ctx.currentTime);
      delayReturn = ctx.createGain();
      delayReturn.gain.setValueAtTime(0.75, ctx.currentTime);

      // 9. Master output & safety limiter
      if (isRemoteStream && (!settings.volume || settings.volume < 0.2)) {
        settings.volume = 1.0;
        saveSettings();
        updateVolumeSliders();
      }
      masterGain = ctx.createGain();
      masterGain.gain.setValueAtTime(0.001, ctx.currentTime);
      masterGain.gain.linearRampToValueAtTime(Math.max(0.001, settings.volume), ctx.currentTime + 0.05);

      limiter = ctx.createDynamicsCompressor();
      limiter.threshold.setValueAtTime(-1.5, ctx.currentTime);
      limiter.knee.setValueAtTime(0, ctx.currentTime);
      limiter.ratio.setValueAtTime(20, ctx.currentTime);
      limiter.attack.setValueAtTime(0.002, ctx.currentTime);
      limiter.release.setValueAtTime(0.05, ctx.currentTime);

      // Routing (gateAnalyser taps post-filter/post-notch output so feedback detector sees notch effect):
      // Mic -> gateGain -> inputGain -> highPass -> vocalLowPass -> antiHowl1 -> antiHowl2 -> gateAnalyser
      micSource.connect(gateGain);
      gateGain.connect(inputGain);
      inputGain.connect(highPass);
      highPass.connect(vocalLowPass);
      vocalLowPass.connect(antiHowl1);
      antiHowl1.connect(antiHowl2);
      antiHowl2.connect(gateAnalyser);
      antiHowl2.connect(presenceEQ);
      presenceEQ.connect(airShelf);
      airShelf.connect(compressor);

      // Dry path
      compressor.connect(dryGain);
      dryGain.connect(masterGain);

      // Reverb path
      compressor.connect(reverbSend);
      reverbSend.connect(reverbNode);
      reverbNode.connect(reverbReturn);
      reverbReturn.connect(masterGain);

      // Delay path
      compressor.connect(delaySend);
      delaySend.connect(delayNode);
      delayNode.connect(delayFilter);
      delayFilter.connect(delayFeedback);
      delayFeedback.connect(delayNode); // feedback loop
      delayFilter.connect(delayReturn);
      delayReturn.connect(masterGain);

      // Final output to destination
      masterGain.connect(limiter);
      limiter.connect(ctx.destination);

      startNoiseGateAndAntiHowl(ctx);

      isRunning = true;
      settings.enabled = true;
      saveSettings();
      updateUiState();
      return true;
    } catch (err) {
      console.error('[VocalMonitor] Erro ao montar grafo de áudio:', err);
      stopMonitoring(true);
      return false;
    }
    } finally {
      isStarting = false;
    }
  }

  function startNoiseGateAndAntiHowl(ctx) {
    if (gateTimer) { clearInterval(gateTimer); gateTimer = null; }
    if (!gateAnalyser || !gateGain) return;
    const timeDomain = new Float32Array(gateAnalyser.fftSize);
    const freqDomain = new Uint8Array(gateAnalyser.frequencyBinCount);
    let lastVocalTime = 0;
    const binSize = ctx.sampleRate / gateAnalyser.fftSize;

    // Danger zone for howling: 1500Hz to 5500Hz
    const minBin = Math.max(1, Math.floor(1500 / binSize));
    const maxBin = Math.min(gateAnalyser.frequencyBinCount - 1, Math.floor(5500 / binSize));

    let howlCandidate = 0;
    let howlCounter = 0;
    const notchSlots = [
      { node: antiHowl1, freq: 0, lastHit: 0 },
      { node: antiHowl2, freq: 0, lastHit: 0 }
    ];

    gateTimer = setInterval(() => {
      if (!isRunning || !gateAnalyser || !gateGain || ctx.state !== 'running') return;

      // 1. Float32 RMS Calculation for Dynamic Noise Gate (avoids 8-bit 1-LSB chatter floor)
      gateAnalyser.getFloatTimeDomainData(timeDomain);
      let sumSquares = 0;
      for (let i = 0; i < timeDomain.length; i++) {
        const sample = timeDomain[i];
        sumSquares += sample * sample;
      }
      const rms = Math.sqrt(sumSquares / timeDomain.length);
      const now = ctx.currentTime;

      // Threshold: phone mic ~ -40dB (RMS ~ 0.009); PC mic ~ -44dB (RMS ~ 0.006)
      const threshold = isRemoteStream ? 0.009 : 0.006;
      if (rms >= threshold) {
        lastVocalTime = now;
        gateGain.gain.setTargetAtTime(1.0, now, 0.006);
      } else if (now - lastVocalTime > 0.280) {
        gateGain.gain.setTargetAtTime(0.0001, now, 0.045);
      }

      // 2. Anti-Howling Feedback Detection (multi-slot allocation + release after quiet period)
      gateAnalyser.getByteFrequencyData(freqDomain);
      let peakBin = 0, peakVal = 0, sumVal = 0;
      for (let b = minBin; b <= maxBin; b++) {
        const val = freqDomain[b];
        sumVal += val;
        if (val > peakVal) {
          peakVal = val;
          peakBin = b;
        }
      }
      const avgVal = sumVal / (maxBin - minBin + 1);

      if (peakVal > 140 && (peakVal - avgVal) > 65) {
        if (Math.abs(peakBin - howlCandidate) <= 2) {
          howlCounter++;
          if (howlCounter >= 3) {
            const detectedFreq = peakBin * binSize;
            const existing = notchSlots.find(s => s.freq > 0 && Math.abs(s.freq - detectedFreq) <= 90);
            if (existing && existing.node) {
              existing.lastHit = now;
              existing.freq = detectedFreq;
              existing.node.frequency.setTargetAtTime(detectedFreq, now, 0.015);
            } else {
              const targetSlot = notchSlots.find(s => s.freq === 0) ||
                notchSlots.reduce((oldest, slot) => (slot.lastHit < oldest.lastHit ? slot : oldest));
              if (targetSlot?.node) {
                targetSlot.freq = detectedFreq;
                targetSlot.lastHit = now;
                targetSlot.node.frequency.setTargetAtTime(detectedFreq, now, 0.015);
              }
            }
            howlCounter = 0;
          }
        } else {
          howlCandidate = peakBin;
          howlCounter = 1;
        }
      } else {
        howlCounter = 0;
      }

      // Gradually release idle notches after 8 seconds so tone recovers naturally
      for (const slot of notchSlots) {
        if (slot.freq > 0 && slot.node && now - slot.lastHit > 8.0) {
          slot.freq = 0;
          slot.node.frequency.setTargetAtTime(20, now, 0.12);
        }
      }
    }, 28);
  }

  function stopMonitoring(instant = false) {
    if (cleanupTimer) { clearTimeout(cleanupTimer); cleanupTimer = 0; }
    const ctx = getAudioContext();
    if (masterGain && ctx && ctx.state === 'running' && !instant) {
      try {
        masterGain.gain.setValueAtTime(masterGain.gain.value, ctx.currentTime);
        masterGain.gain.linearRampToValueAtTime(0.0001, ctx.currentTime + 0.03);
      } catch {}
    }

    const doCleanup = () => {
      cleanupTimer = 0;
      if (gateTimer) { clearInterval(gateTimer); gateTimer = null; }
      try {
        if (activeStream && !isRemoteStream) {
          activeStream.getTracks().forEach(track => track.stop());
        }
      } catch {}
      activeStream = null;

      try {
        gateGain?.disconnect();
        gateAnalyser?.disconnect();
        vocalLowPass?.disconnect();
        antiHowl1?.disconnect();
        antiHowl2?.disconnect();
        micSource?.disconnect();
        inputGain?.disconnect();
        highPass?.disconnect();
        presenceEQ?.disconnect();
        airShelf?.disconnect();
        compressor?.disconnect();
        dryGain?.disconnect();
        reverbSend?.disconnect();
        reverbNode?.disconnect();
        reverbReturn?.disconnect();
        delaySend?.disconnect();
        delayNode?.disconnect();
        delayFeedback?.disconnect();
        delayFilter?.disconnect();
        delayReturn?.disconnect();
        masterGain?.disconnect();
        limiter?.disconnect();
      } catch {}

      micSource = null;
      inputGain = null;
      highPass = null;
      presenceEQ = null;
      airShelf = null;
      compressor = null;
      dryGain = null;
      reverbSend = null;
      reverbNode = null;
      reverbReturn = null;
      delaySend = null;
      delayNode = null;
      delayFeedback = null;
      delayFilter = null;
      delayReturn = null;
      masterGain = null;
      limiter = null;
      gateGain = null;
      gateAnalyser = null;
      vocalLowPass = null;
      antiHowl1 = null;
      antiHowl2 = null;
      isRunning = false;
      isRemoteStream = false;
      settings.enabled = false;
      saveSettings();
      updateUiState();
    };

    if (instant) {
      doCleanup();
    } else {
      cleanupTimer = setTimeout(doCleanup, 40);
    }
  }

  function setVolume(val) {
    const vol = Math.max(0, Math.min(1.5, Number(val)));
    settings.volume = vol;
    saveSettings();
    const ctx = getAudioContext();
    if (masterGain && ctx && isRunning) {
      try {
        masterGain.gain.setTargetAtTime(vol, ctx.currentTime, 0.02);
      } catch {}
    }
    updateVolumeSliders();
  }

  function setReverb(val) {
    const amt = Math.max(0, Math.min(1.0, Number(val)));
    settings.reverb = amt;
    saveSettings();
    const ctx = getAudioContext();
    if (reverbSend && ctx && isRunning) {
      try {
        reverbSend.gain.setTargetAtTime(amt, ctx.currentTime, 0.02);
      } catch {}
    }
    const slider = document.getElementById('vocalFxReverb');
    if (slider && slider.value !== String(amt)) slider.value = String(amt);
    const valSpan = document.getElementById('vocalFxReverbVal');
    if (valSpan) valSpan.textContent = `${Math.round(amt * 100)}%`;
  }

  function setDelay(val) {
    const amt = Math.max(0, Math.min(1.0, Number(val)));
    settings.delay = amt;
    saveSettings();
    const ctx = getAudioContext();
    if (delaySend && ctx && isRunning) {
      try {
        delaySend.gain.setTargetAtTime(amt, ctx.currentTime, 0.02);
      } catch {}
    }
    const slider = document.getElementById('vocalFxDelay');
    if (slider && slider.value !== String(amt)) slider.value = String(amt);
    const valSpan = document.getElementById('vocalFxDelayVal');
    if (valSpan) valSpan.textContent = `${Math.round(amt * 100)}%`;
  }

  function applyPreset(presetKey) {
    if (!presets[presetKey]) return;
    settings.preset = presetKey;
    const p = presets[presetKey];
    setReverb(p.reverb);
    setDelay(p.delay);
    const ctx = getAudioContext();
    if (ctx && isRunning) {
      try {
        const presenceVal = isRemoteStream ? Math.min(2.0, p.presence) : p.presence;
        const airVal = isRemoteStream ? Math.min(1.5, p.air) : p.air;
        if (presenceEQ) presenceEQ.gain.setTargetAtTime(presenceVal, ctx.currentTime, 0.03);
        if (airShelf) airShelf.gain.setTargetAtTime(airVal, ctx.currentTime, 0.03);
      } catch {}
    }
    saveSettings();
    updatePresetButtons();
    updateUiState();
  }

  async function setDevice(deviceId) {
    settings.deviceId = deviceId || '';
    saveSettings();
    if (isRunning) {
      stopMonitoring(true);
      await startMonitoring();
    }
  }
  window.addEventListener('pagehide', () => stopMonitoring(true));

  // UI Dialog creation
  let dialog = null;
  function ensureDialog() {
    if (dialog) return dialog;

    dialog = document.createElement('dialog');
    dialog.id = 'vocalFxDialog';
    dialog.className = 'vocal-fx-dialog';
    dialog.setAttribute('aria-label', 'Retorno e efeitos de voz');

    dialog.innerHTML = `
      <div class="vocal-fx-card">
        <header class="vocal-fx-head">
          <div class="vocal-fx-title">
            <span class="vocal-fx-badge">ÁUDIO AO VIVO</span>
            <h2>Voz & Efeitos de Palco</h2>
          </div>
          <button type="button" class="x" id="closeVocalFx" aria-label="Fechar">×</button>
        </header>

        <p class="vocal-fx-desc">Ouça sua própria voz em tempo real com efeitos de estúdio, compressão e reverberação de palco.</p>

        <aside class="vocal-fx-headphone-tip">
          <span class="tip-icon">🎧</span>
          <div>
            <strong>Recomendamos fones de ouvido</strong>
            <p>Usar caixas de som com o retorno ligado pode causar microfonia ou eco indesejado.</p>
          </div>
        </aside>

        <div class="vocal-fx-toggle-box">
          <button type="button" class="btn vocal-toggle-btn" id="vocalFxMainToggle">
            <span class="toggle-icon">🎤</span>
            <span id="vocalToggleText">Ativar retorno da voz</span>
          </button>
          <span class="vocal-status-chip" id="vocalStatusChip">Desativado</span>
        </div>

        <div class="vocal-fx-section">
          <label class="vocal-device-label">
            <span>Microfone de entrada</span>
            <select id="vocalFxDeviceSelect"></select>
          </label>
        </div>

        <div class="vocal-fx-section">
          <span class="section-label">Estilo do efeito vocal</span>
          <div class="vocal-presets-grid" id="vocalPresetsGrid">
            ${Object.entries(presets).map(([key, p]) => `
              <button type="button" class="vocal-preset-btn ${settings.preset === key ? 'selected' : ''}" data-vocal-preset="${key}">
                <strong>${p.name}</strong>
                <small>${p.desc}</small>
              </button>
            `).join('')}
          </div>
        </div>

        <div class="vocal-fx-sliders">
          <label class="vocal-slider-row">
            <div class="slider-head">
              <span>Volume da sua voz</span>
              <b id="vocalFxVolumeVal">${Math.round(settings.volume * 100)}%</b>
            </div>
            <input type="range" min="0" max="1.5" step="0.02" value="${settings.volume}" id="vocalFxVolume">
          </label>

          <label class="vocal-slider-row">
            <div class="slider-head">
              <span>Reverb (Espaço de palco)</span>
              <b id="vocalFxReverbVal">${Math.round(settings.reverb * 100)}%</b>
            </div>
            <input type="range" min="0" max="1" step="0.02" value="${settings.reverb}" id="vocalFxReverb">
          </label>

          <label class="vocal-slider-row">
            <div class="slider-head">
              <span>Eco (Delay de karaokê)</span>
              <b id="vocalFxDelayVal">${Math.round(settings.delay * 100)}%</b>
            </div>
            <input type="range" min="0" max="1" step="0.02" value="${settings.delay}" id="vocalFxDelay">
          </label>
        </div>

        <footer class="vocal-fx-foot">
          <button type="button" class="btn secondary" id="closeVocalFxBottom">Pronto</button>
        </footer>
      </div>
    `;

    document.body.append(dialog);

    // Event listeners
    dialog.querySelector('#closeVocalFx').onclick = () => dialog.close();
    dialog.querySelector('#closeVocalFxBottom').onclick = () => dialog.close();
    dialog.addEventListener('click', e => {
      if (e.target === dialog) dialog.close();
    });

    const toggleBtn = dialog.querySelector('#vocalFxMainToggle');
    toggleBtn.onclick = async () => {
      if (isRunning) {
        stopMonitoring();
      } else {
        await startMonitoring();
      }
    };

    dialog.querySelectorAll('[data-vocal-preset]').forEach(btn => {
      btn.onclick = () => applyPreset(btn.dataset.vocalPreset);
    });

    const volSlider = dialog.querySelector('#vocalFxVolume');
    volSlider.oninput = e => {
      setVolume(e.target.value);
      dialog.querySelector('#vocalFxVolumeVal').textContent = `${Math.round(e.target.value * 100)}%`;
    };

    const revSlider = dialog.querySelector('#vocalFxReverb');
    revSlider.oninput = e => {
      setReverb(e.target.value);
    };

    const dlySlider = dialog.querySelector('#vocalFxDelay');
    dlySlider.oninput = e => {
      setDelay(e.target.value);
    };

    const devSelect = dialog.querySelector('#vocalFxDeviceSelect');
    devSelect.onchange = e => {
      setDevice(e.target.value);
    };

    return dialog;
  }

  async function populateDevices() {
    const select = document.getElementById('vocalFxDeviceSelect');
    if (!select) return;
    if (isRemoteStream) {
      select.innerHTML = '<option value="remote_phone" selected>📱 Microfone do Celular (Sem Fio Conectado)</option>';
      select.disabled = true;
      return;
    }
    select.disabled = false;
    if (!navigator.mediaDevices?.enumerateDevices) return;
    try {
      const devices = await navigator.mediaDevices.enumerateDevices();
      const audioInputs = devices.filter(d => d.kind === 'audioinput');
      select.innerHTML = '<option value="">Microfone padrão do sistema</option>';
      for (const d of audioInputs) {
        if (!d.deviceId || d.deviceId === 'default') continue;
        const opt = document.createElement('option');
        opt.value = d.deviceId;
        opt.textContent = d.label || `Microfone ${select.options.length}`;
        if (d.deviceId === settings.deviceId) opt.selected = true;
        select.append(opt);
      }
    } catch {}
  }

  function updatePresetButtons() {
    document.querySelectorAll('[data-vocal-preset]').forEach(btn => {
      btn.classList.toggle('selected', btn.dataset.vocalPreset === settings.preset);
    });
  }

  function updateVolumeSliders() {
    const slider = document.getElementById('vocalFxVolume');
    if (slider && slider.value !== String(settings.volume)) slider.value = String(settings.volume);
    const val = document.getElementById('vocalFxVolumeVal');
    if (val) val.textContent = `${Math.round(settings.volume * 100)}%`;

    const micFull = document.querySelector('[data-full-volume="Mic"]');
    if (micFull && micFull.value !== String(settings.volume)) micFull.value = String(settings.volume);
  }

  function updateUiState() {
    const chip = document.getElementById('vocalStatusChip');
    const toggleText = document.getElementById('vocalToggleText');
    const toggleBtn = document.getElementById('vocalFxMainToggle');
    const stageBtn = document.getElementById('stageVocalFx');

    const modeName = isRemoteStream ? '📱 Celular Sem Fio' : (presets[settings.preset]?.name || 'Palco');
    if (chip) {
      chip.textContent = isRunning ? `Ativo · ${modeName}` : 'Desativado';
      chip.classList.toggle('live', isRunning);
    }
    if (toggleText) {
      toggleText.textContent = isRunning ? 'Desativar retorno da voz' : 'Ativar retorno da voz';
    }
    if (toggleBtn) {
      toggleBtn.classList.toggle('secondary', isRunning);
    }
    if (stageBtn) {
      stageBtn.classList.toggle('active', isRunning);
      stageBtn.title = isRunning ? `Retorno vocal ativo (${modeName})` : 'Configurar retorno e efeitos de voz';
      const label = stageBtn.querySelector('.palco-control-label');
      if (label) label.textContent = isRunning ? (isRemoteStream ? 'Voz: Celular' : `Voz: ${presets[settings.preset]?.name || 'On'}`) : 'Voz';
    }

    window.dispatchEvent(new CustomEvent('voxstage-vocal-monitor-state', {
      detail: { running: isRunning, isRemoteStream, preset: settings.preset, volume: settings.volume }
    }));
  }

  function openDialog() {
    const d = ensureDialog();
    populateDevices();
    updatePresetButtons();
    updateVolumeSliders();
    updateUiState();
    d.showModal();
  }

  // Inject styles for dialog and controls
  const style = document.createElement('style');
  style.id = 'vocal-fx-styles';
  style.textContent = `
    .vocal-fx-dialog{border:0;padding:0;background:transparent;max-width:min(620px,calc(100vw - 32px));border-radius:20px;box-shadow:0 24px 80px rgba(0,0,0,0.8);color:#eee}
    .vocal-fx-dialog::backdrop{background:rgba(8,9,11,0.75);backdrop-filter:blur(10px)}
    .vocal-fx-card{background:linear-gradient(145deg,#202124,#151518);border:1px solid #414148;border-radius:20px;padding:24px 26px;display:flex;flex-direction:column;gap:18px;max-height:88vh;overflow-y:auto}
    .vocal-fx-head{display:flex;justify-content:space-between;align-items:flex-start}
    .vocal-fx-title h2{margin:4px 0 0;font:750 22px Manrope,sans-serif;color:#f6f5f3;letter-spacing:-0.5px}
    .vocal-fx-badge{font-size:9px;font-weight:800;letter-spacing:1.5px;color:var(--cyan,#74dbd3);text-transform:uppercase}
    .vocal-fx-desc{margin:0;font-size:12px;color:#a0a0a8;line-height:1.5}
    .vocal-fx-headphone-tip{display:flex;align-items:center;gap:12px;padding:12px 14px;border-radius:12px;background:rgba(116,219,211,0.08);border:1px solid rgba(116,219,211,0.22);color:#d0f0ed;font-size:11px}
    .vocal-fx-headphone-tip .tip-icon{font-size:24px;flex:none}
    .vocal-fx-headphone-tip strong{display:block;color:#74dbd3;font-size:12px;margin-bottom:2px}
    .vocal-fx-headphone-tip p{margin:0;color:#b2dedb;line-height:1.4}
    .vocal-fx-toggle-box{display:flex;align-items:center;justify-content:space-between;gap:14px;padding:12px 16px;background:#18191c;border:1px solid #33343a;border-radius:14px}
    .vocal-toggle-btn{display:inline-flex;align-items:center;gap:10px;font-size:13px;padding:10px 18px;font-weight:700}
    .vocal-status-chip{font-size:11px;font-weight:700;padding:5px 11px;border-radius:20px;background:#28292e;color:#8e8f96}
    .vocal-status-chip.live{background:rgba(116,219,211,0.18);color:#74dbd3;border:1px solid rgba(116,219,211,0.35);animation:vocalPulse 2s infinite ease-in-out}
    @keyframes vocalPulse{0%,100%{opacity:1}50%{opacity:0.75}}
    .vocal-fx-section{display:flex;flex-direction:column;gap:8px}
    .vocal-device-label{display:flex;flex-direction:column;gap:6px;font-size:11px;color:#bdbdc2;font-weight:600}
    .vocal-device-label select{background:#121214;color:#eee;border:1px solid #38383e;border-radius:9px;padding:9px 12px;font:500 12px 'DM Sans',sans-serif;outline:none}
    .section-label{font-size:11px;font-weight:700;color:#aaa;text-transform:uppercase;letter-spacing:1px}
    .vocal-presets-grid{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:8px}
    .vocal-preset-btn{background:#1a1a1d;border:1px solid #323237;border-radius:12px;padding:12px;text-align:left;color:#ddd;transition:border-color .16s,background .16s,transform .16s}
    .vocal-preset-btn:hover{border-color:#555;background:#222227;transform:translateY(-1px)}
    .vocal-preset-btn.selected{border-color:var(--cyan,#74dbd3);background:rgba(116,219,211,0.1);color:#fff;box-shadow:0 0 16px rgba(116,219,211,0.15)}
    .vocal-preset-btn strong{display:block;font-size:13px;color:#fff;margin-bottom:3px}
    .vocal-preset-btn.selected strong{color:var(--cyan,#74dbd3)}
    .vocal-preset-btn small{display:block;font-size:10px;color:#8e8e96;line-height:1.35}
    .vocal-fx-sliders{display:flex;flex-direction:column;gap:12px;background:#17171a;border:1px solid #2e2e33;border-radius:14px;padding:14px 16px}
    .vocal-slider-row{display:flex;flex-direction:column;gap:6px}
    .slider-head{display:flex;justify-content:space-between;font-size:11px;color:#ccc}
    .slider-head b{color:var(--cyan,#74dbd3);font-variant-numeric:tabular-nums}
    .vocal-slider-row input[type=range]{accent-color:var(--cyan,#74dbd3);width:100%;height:5px;cursor:pointer}
    .vocal-fx-foot{display:flex;justify-content:flex-end;margin-top:6px}
    .vocal-fx-foot .btn{min-width:100px;justify-content:center}
    .vocal-fx-btn.active{border-color:var(--cyan,#74dbd3)!important;color:var(--cyan,#74dbd3)!important;box-shadow:0 0 14px rgba(116,219,211,0.28)!important}
    @media(max-width:540px){.vocal-presets-grid{grid-template-columns:1fr}}
  `;
  document.head.append(style);

  // Expose API
  window.VoxStageVocalMonitor = {
    get isRunning() { return isRunning; },
    get isRemoteStream() { return isRemoteStream; },
    get settings() { return { ...settings }; },
    getVolume: () => settings.volume,
    start: startMonitoring,
    connectRemoteStream: async (stream) => {
      if (isRunning) stopMonitoring(true);
      return await startMonitoring(stream);
    },
    stop: stopMonitoring,
    toggle: async () => {
      if (isRunning) { stopMonitoring(); return false; }
      return await startMonitoring();
    },
    setVolume,
    setReverb,
    setDelay,
    applyPreset,
    setDevice,
    openDialog
  };
})();
