/* VoxStage 2.0 - Stage Celebration: Intro Splash, Sound Effects & Outro Scoreboard */
(() => {
  'use strict';

  // --- 1. Procedural Audio Synthesizer (Web Audio API) ---
  let sfxCtx = null;
  let sfxLimiter = null;
  function getSfxContext() {
    const shared = window.audioContext || window.VoxStageAudioContext;
    if (shared && shared.state !== 'closed') {
      if (shared.state === 'suspended') void shared.resume();
      return shared;
    }
    if (!sfxCtx || sfxCtx.state === 'closed') {
      const AudioCtx = window.AudioContext || window.webkitAudioContext;
      sfxCtx = new AudioCtx();
      sfxLimiter = null;
    }
    if (sfxCtx.state === 'suspended') {
      void sfxCtx.resume();
    }
    return sfxCtx;
  }

  function getSfxOutput(ctx) {
    if (ctx === sfxCtx) {
      if (!sfxLimiter) {
        sfxLimiter = ctx.createDynamicsCompressor();
        sfxLimiter.threshold.value = -1.5;
        sfxLimiter.knee.value = 0;
        sfxLimiter.ratio.value = 20;
        sfxLimiter.attack.value = 0.002;
        sfxLimiter.release.value = 0.08;
        sfxLimiter.connect(ctx.destination);
      }
      return sfxLimiter;
    }
    return ctx.destination;
  }

  function createPinkNoiseBuffer(ctx, duration) {
    const sampleRate = ctx.sampleRate;
    const buffer = ctx.createBuffer(2, Math.max(1, Math.floor(sampleRate * duration)), sampleRate);
    for (let ch = 0; ch < 2; ch++) {
      const data = buffer.getChannelData(ch);
      let b0 = 0, b1 = 0, b2 = 0, b3 = 0, b4 = 0, b5 = 0, b6 = 0;
      for (let i = 0; i < data.length; i++) {
        const white = Math.random() * 2 - 1;
        b0 = 0.99886 * b0 + white * 0.0555179;
        b1 = 0.99332 * b1 + white * 0.0750759;
        b2 = 0.96900 * b2 + white * 0.1538520;
        b3 = 0.86650 * b3 + white * 0.3104856;
        b4 = 0.55000 * b4 + white * 0.5329522;
        b5 = -0.7616 * b5 - white * 0.0168980;
        const pink = b0 + b1 + b2 + b3 + b4 + b5 + b6 + white * 0.5362;
        b6 = white * 0.115926;
        data[i] = pink * 0.14;
      }
    }
    return buffer;
  }

  function playProceduralCrowd(ctx, { duration = 3.5, intensity = 'medium', whistles = false }) {
    const buffer = createPinkNoiseBuffer(ctx, duration);
    const sampleRate = ctx.sampleRate;
    // Add applause burst spikes
    for (let ch = 0; ch < 2; ch++) {
      const data = buffer.getChannelData(ch);
      const density = intensity === 'huge' ? 0.35 : intensity === 'medium' ? 0.22 : 0.08;
      for (let i = 0; i < data.length; i++) {
        const t = i / sampleRate;
        let env = 1.0;
        if (t < 0.6) env = t / 0.6;
        else if (t > duration - 1.0) env = Math.max(0, (duration - t) / 1.0);
        let claps = 0;
        if (Math.random() < density) {
          claps = (Math.random() * 2 - 1) * (0.35 + Math.random() * 0.55);
        }
        data[i] = (data[i] + claps * 0.28) * env;
      }
    }

    const source = ctx.createBufferSource();
    source.buffer = buffer;

    const filter = ctx.createBiquadFilter();
    filter.type = 'bandpass';
    filter.frequency.value = intensity === 'huge' ? 1250 : 950;
    filter.Q.value = 1.3;

    const gain = ctx.createGain();
    const peakGain = intensity === 'huge' ? 0.95 : intensity === 'medium' ? 0.6 : 0.35;
    gain.gain.setValueAtTime(0.001, ctx.currentTime);
    gain.gain.exponentialRampToValueAtTime(peakGain, ctx.currentTime + 0.4);
    gain.gain.setValueAtTime(peakGain, ctx.currentTime + duration - 0.9);
    gain.gain.exponentialRampToValueAtTime(0.001, ctx.currentTime + duration);

    source.connect(filter);
    filter.connect(gain);
    gain.connect(getSfxOutput(ctx));
    source.start();

    if (whistles) {
      playCrowdWhistle(ctx, ctx.currentTime + 0.35);
      playCrowdWhistle(ctx, ctx.currentTime + 1.1);
      if (intensity === 'huge') playCrowdWhistle(ctx, ctx.currentTime + 1.8);
    }
  }

  function playCrowdWhistle(ctx, startTime) {
    const osc = ctx.createOscillator();
    const gain = ctx.createGain();
    osc.type = 'sine';
    const baseFreq = 2100 + Math.random() * 600;
    osc.frequency.setValueAtTime(baseFreq, startTime);
    osc.frequency.exponentialRampToValueAtTime(baseFreq + 700, startTime + 0.25);
    osc.frequency.exponentialRampToValueAtTime(baseFreq + 300, startTime + 0.55);

    gain.gain.setValueAtTime(0.001, startTime);
    gain.gain.linearRampToValueAtTime(0.12, startTime + 0.1);
    gain.gain.exponentialRampToValueAtTime(0.001, startTime + 0.58);

    osc.connect(gain);
    gain.connect(getSfxOutput(ctx));
    osc.start(startTime);
    osc.stop(startTime + 0.6);
  }

  function playBrassFanfare(ctx, startTime) {
    const chords = [
      [261.63, 329.63, 392.00], // C major
      [329.63, 392.00, 523.25], // C major inversion
      [392.00, 523.25, 659.25]  // High triumphant C major
    ];
    chords.forEach((chord, step) => {
      const stepTime = startTime + step * 0.22;
      chord.forEach(freq => {
        const osc = ctx.createOscillator();
        const filter = ctx.createBiquadFilter();
        const gain = ctx.createGain();
        osc.type = 'sawtooth';
        osc.frequency.setValueAtTime(freq, stepTime);

        filter.type = 'lowpass';
        filter.frequency.setValueAtTime(1400, stepTime);
        filter.frequency.exponentialRampToValueAtTime(3200, stepTime + 0.08);
        filter.frequency.exponentialRampToValueAtTime(1200, stepTime + 0.45);

        gain.gain.setValueAtTime(0.001, stepTime);
        gain.gain.linearRampToValueAtTime(0.09, stepTime + 0.05);
        gain.gain.exponentialRampToValueAtTime(0.001, stepTime + (step === 2 ? 0.9 : 0.35));

        osc.connect(filter);
        filter.connect(gain);
        gain.connect(getSfxOutput(ctx));
        osc.start(stepTime);
        osc.stop(stepTime + (step === 2 ? 0.95 : 0.4));
      });
    });
  }

  function playSadTrombone(ctx, startTime) {
    // Universal cartoon sad trombone "Womp-womp-womp-waaaah"
    // Notes: Eb3 (155.6Hz), D3 (146.8Hz), Db3 (138.6Hz), C3 (130.8Hz sliding to 88Hz)
    const notes = [
      { f: 155.56, dur: 0.38, slide: null },
      { f: 146.83, dur: 0.38, slide: null },
      { f: 138.59, dur: 0.38, slide: null },
      { f: 130.81, dur: 1.35, slide: 88.0 }
    ];
    let time = startTime;
    notes.forEach((note, idx) => {
      const osc = ctx.createOscillator();
      const filter = ctx.createBiquadFilter();
      const gain = ctx.createGain();

      osc.type = 'sawtooth';
      osc.frequency.setValueAtTime(note.f, time);
      if (note.slide) {
        osc.frequency.setValueAtTime(note.f, time + 0.2);
        osc.frequency.linearRampToValueAtTime(note.slide, time + note.dur);
      }

      // Wah-wah filter modulation
      filter.type = 'lowpass';
      filter.Q.value = 5.5;
      filter.frequency.setValueAtTime(350, time);
      filter.frequency.exponentialRampToValueAtTime(1100, time + 0.1);
      filter.frequency.exponentialRampToValueAtTime(280, time + note.dur);

      gain.gain.setValueAtTime(0.001, time);
      gain.gain.linearRampToValueAtTime(0.22, time + 0.04);
      gain.gain.setValueAtTime(0.18, time + note.dur - 0.08);
      gain.gain.exponentialRampToValueAtTime(0.001, time + note.dur);

      osc.connect(filter);
      filter.connect(gain);
      gain.connect(getSfxOutput(ctx));

      osc.start(time);
      osc.stop(time + note.dur);
      time += note.dur + (idx === 2 ? 0.08 : 0.04);
    });

    // Gentle comical murmuring groans / boos
    const murmurBuffer = createPinkNoiseBuffer(ctx, 2.8);
    const mSource = ctx.createBufferSource();
    mSource.buffer = murmurBuffer;
    const mFilter = ctx.createBiquadFilter();
    mFilter.type = 'lowpass';
    mFilter.frequency.value = 380;
    const mGain = ctx.createGain();
    mGain.gain.setValueAtTime(0.001, startTime + 0.4);
    mGain.gain.linearRampToValueAtTime(0.25, startTime + 1.2);
    mGain.gain.exponentialRampToValueAtTime(0.001, startTime + 3.0);
    mSource.connect(mFilter);
    mFilter.connect(mGain);
    mGain.connect(getSfxOutput(ctx));
    mSource.start(startTime + 0.4);
  }

  function playStarDing(ctx, startTime, index = 0) {
    const freqs = [523.25, 659.25, 783.99, 987.77, 1046.50]; // C5, E5, G5, B5, C6
    const osc = ctx.createOscillator();
    const gain = ctx.createGain();
    osc.type = 'sine';
    osc.frequency.setValueAtTime(freqs[index % freqs.length], startTime);

    gain.gain.setValueAtTime(0.001, startTime);
    gain.gain.linearRampToValueAtTime(0.22, startTime + 0.02);
    gain.gain.exponentialRampToValueAtTime(0.001, startTime + 0.45);

    osc.connect(gain);
    gain.connect(getSfxOutput(ctx));
    osc.start(startTime);
    osc.stop(startTime + 0.48);
  }

  function playTickSound(ctx, startTime) {
    const osc = ctx.createOscillator();
    const gain = ctx.createGain();
    osc.type = 'triangle';
    osc.frequency.setValueAtTime(1400, startTime);
    gain.gain.setValueAtTime(0.08, startTime);
    gain.gain.exponentialRampToValueAtTime(0.001, startTime + 0.035);
    osc.connect(gain);
    gain.connect(getSfxOutput(ctx));
    osc.start(startTime);
    osc.stop(startTime + 0.04);
  }

  // Master Sound Dispatcher (procedural synth avoids guaranteed 404 requests for absent sounds/)
  async function playStageSfx(name) {
    try {
      const ctx = getSfxContext();
      const now = ctx.currentTime;
      if (name === 'intro-cheer') {
        playProceduralCrowd(ctx, { duration: 3.6, intensity: 'huge', whistles: true });
      } else if (name === 'cheer-huge') {
        playProceduralCrowd(ctx, { duration: 5.0, intensity: 'huge', whistles: true });
        playBrassFanfare(ctx, now + 0.1);
      } else if (name === 'applause-medium') {
        playProceduralCrowd(ctx, { duration: 3.8, intensity: 'medium', whistles: false });
      } else if (name === 'boo-funny') {
        playSadTrombone(ctx, now);
      } else if (name === 'star-ding') {
        playStarDing(ctx, now);
      } else if (name === 'tick') {
        playTickSound(ctx, now);
      }
    } catch (err) {
      console.warn('Procedural SFX failed:', err);
    }
  }

  // --- 2. Confetti Particle Canvas ---
  function launchConfetti(canvas, durationMs = 4500) {
    if (!canvas) return () => {};
    if (window.matchMedia?.('(prefers-reduced-motion: reduce)').matches) return () => {};
    const ctx = canvas.getContext('2d');
    if (!ctx) return () => {};

    canvas.width = canvas.parentElement?.clientWidth || window.innerWidth;
    canvas.height = canvas.parentElement?.clientHeight || window.innerHeight;

    const colors = ['#d4fb69', '#ff5983', '#59d2ff', '#ffe159', '#b969ff', '#ffffff'];
    const particles = [];
    const count = 90;

    for (let i = 0; i < count; i++) {
      particles.push({
        x: canvas.width / 2 + (Math.random() * 200 - 100),
        y: canvas.height * 0.45,
        vx: (Math.random() - 0.5) * 16,
        vy: -Math.random() * 14 - 4,
        size: Math.random() * 8 + 5,
        color: colors[Math.floor(Math.random() * colors.length)],
        rotation: Math.random() * Math.PI * 2,
        vRot: (Math.random() - 0.5) * 0.25,
        alpha: 1.0
      });
    }

    const start = performance.now();
    let animId = 0;
    let stopped = false;

    const stop = () => {
      if (stopped) return;
      stopped = true;
      if (animId) cancelAnimationFrame(animId);
      ctx.clearRect(0, 0, canvas.width, canvas.height);
      canvas.width = 0;
      canvas.height = 0;
    };

    function frame(now) {
      if (stopped) return;
      const elapsed = now - start;
      if (elapsed > durationMs) {
        stop();
        return;
      }

      ctx.clearRect(0, 0, canvas.width, canvas.height);
      const gravity = 0.38;

      particles.forEach(p => {
        p.x += p.vx;
        p.y += p.vy;
        p.vy += gravity;
        p.vx *= 0.985;
        p.rotation += p.vRot;

        if (elapsed > durationMs - 1200) {
          p.alpha = Math.max(0, (durationMs - elapsed) / 1200);
        }

        ctx.save();
        ctx.translate(p.x, p.y);
        ctx.rotate(p.rotation);
        ctx.fillStyle = p.color;
        ctx.globalAlpha = p.alpha;
        ctx.fillRect(-p.size / 2, -p.size / 2, p.size, p.size * 0.65);
        ctx.restore();
      });

      animId = requestAnimationFrame(frame);
    }
    animId = requestAnimationFrame(frame);
    return stop;
  }

  // --- 3. Intro Splash Screen ---
  let cancelActiveIntro = null;
  let cancelActiveScoreboard = null;
  const isEnglishUi = () => (typeof window.getInterfaceLanguage === 'function' ? window.getInterfaceLanguage() : document.documentElement.lang) === 'en-US';

  function createIntroElements(stage) {
    let intro = document.getElementById('stageIntroSplash');
    if (!intro) {
      intro = document.createElement('div');
      intro.id = 'stageIntroSplash';
      intro.className = 'stage-celebration-overlay stage-intro-splash';
      intro.setAttribute('role', 'dialog');
      intro.setAttribute('aria-modal', 'true');
      intro.setAttribute('aria-labelledby', 'introSingerName');
      intro.hidden = true;
      intro.innerHTML = `
        <div class="stage-celebration-card intro-card">
          <div class="intro-badge">
            <span class="intro-pulse-dot"></span>
            <span id="introBadgeText">🎤 NO PALCO AGORA</span>
          </div>
          <h1 class="intro-singer-name" id="introSingerName"></h1>
          <div class="intro-song-info">
            <h2 class="intro-song-title" id="introSongTitle"></h2>
            <p class="intro-song-artist" id="introSongArtist"></p>
          </div>
          <div class="intro-countdown-wrap">
            <div class="intro-progress-bar"><div class="intro-progress-fill" id="introProgressFill"></div></div>
            <span class="intro-countdown-text" id="introCountdownText">Prepare sua voz…</span>
          </div>
          <button type="button" class="intro-skip-btn" id="introSkipBtn">
            <span>Pular introdução</span>
            <small>[Espaço]</small>
          </button>
        </div>
      `;
      stage.append(intro);
    }
    return intro;
  }

  window.cancelStageIntroSplash = () => { if (cancelActiveIntro) cancelActiveIntro(); };
  window.showStageIntroSplash = function (song, singer = 'Convidado') {
    const stage = document.getElementById('display');
    if (!stage) return Promise.resolve();

    // Ensure stage is open
    stage.classList.add('show');
    stage.classList.remove('mobile-controls-hidden');

    if (cancelActiveIntro) cancelActiveIntro();
    const intro = createIntroElements(stage);
    const en = isEnglishUi;
    const previousFocus = document.activeElement;

    const singerName = singer && singer !== 'Palco' ? singer : (en() ? 'Guest Singer' : 'Convidado');
    document.getElementById('introBadgeText').textContent = en() ? '🎤 UP ON STAGE' : '🎤 NO PALCO AGORA';
    document.getElementById('introSingerName').textContent = singerName;
    document.getElementById('introSongTitle').textContent = song?.title || '';
    document.getElementById('introSongArtist').textContent = song?.artist || '';
    const skipBtn = document.getElementById('introSkipBtn');
    skipBtn.innerHTML = en() ? '<span>Skip intro</span> <small>[Space]</small>' : '<span>Pular introdução</span> <small>[Espaço]</small>';

    intro.hidden = false;
    intro.classList.remove('hiding');
    intro.classList.add('active');
    try { skipBtn.focus({ preventScroll: true }); } catch {}

    // Trigger Crowd Cheer SFX!
    playStageSfx('intro-cheer');

    return new Promise(resolve => {
      let cleaned = false;
      let hideTimer = 0;
      const keyHandler = e => {
        if (e.key === ' ' || e.key === 'Enter' || e.key === 'Escape') {
          e.preventDefault();
          finishIntro();
        }
      };
      const finishIntro = () => {
        if (cleaned) return;
        cleaned = true;
        cancelActiveIntro = null;
        clearInterval(timer);
        window.removeEventListener('keydown', keyHandler, true);
        intro.classList.add('hiding');
        hideTimer = setTimeout(() => {
          if (cancelActiveIntro) { resolve(); return; }
          intro.hidden = true;
          intro.classList.remove('active', 'hiding');
          try { previousFocus?.focus?.({ preventScroll: true }); } catch {}
          resolve();
        }, 320);
      };
      cancelActiveIntro = () => {
        clearTimeout(hideTimer);
        finishIntro();
      };

      skipBtn.onclick = finishIntro;
      intro.onclick = e => { if (e.target === intro) finishIntro(); };
      window.addEventListener('keydown', keyHandler, true);

      // 3.5 seconds animated countdown
      const startTime = performance.now();
      const totalMs = 3500;
      const fillEl = document.getElementById('introProgressFill');
      const textEl = document.getElementById('introCountdownText');

      const timer = setInterval(() => {
        const elapsed = performance.now() - startTime;
        const progress = Math.min(1, elapsed / totalMs);
        if (fillEl) fillEl.style.width = `${Math.round(progress * 100)}%`;

        const remainingSec = Math.ceil((totalMs - elapsed) / 1000);
        if (textEl) {
          if (remainingSec > 0) {
            textEl.textContent = en() ? `Get ready in ${remainingSec}…` : `Prepare sua voz em ${remainingSec}…`;
          } else {
            textEl.textContent = en() ? '🎤 SING!' : '🎤 SOLTA A VOZ!';
          }
        }

        if (elapsed >= totalMs) {
          finishIntro();
        }
      }, 50);
    });
  };

  // --- 4. Outro Scoreboard Celebration Screen ---
  function createScoreboardElements(stage) {
    let board = document.getElementById('stageScoreboardOverlay');
    if (!board) {
      board = document.createElement('div');
      board.id = 'stageScoreboardOverlay';
      board.className = 'stage-celebration-overlay stage-scoreboard-overlay';
      board.setAttribute('role', 'dialog');
      board.setAttribute('aria-modal', 'true');
      board.setAttribute('aria-labelledby', 'scoreboardSongTitle');
      board.hidden = true;
      board.innerHTML = `
        <canvas id="stageConfettiCanvas" class="stage-confetti-canvas"></canvas>
        <div class="stage-celebration-card scoreboard-card">
          <div class="scoreboard-header">
            <span class="scoreboard-eyebrow" id="scoreboardEyebrow">FIM DO SHOW</span>
            <h2 class="scoreboard-song-title" id="scoreboardSongTitle"></h2>
            <p class="scoreboard-singer-tag" id="scoreboardSingerTag"></p>
          </div>

          <div class="scoreboard-reaction-badge" id="scoreboardReactionBadge"></div>
          <h3 class="scoreboard-reaction-title" id="scoreboardReactionTitle"></h3>
          <p class="scoreboard-reaction-sub" id="scoreboardReactionSub"></p>

          <div class="scoreboard-points-wrap">
            <span class="scoreboard-points-label" id="scoreboardPointsLabel">PONTUAÇÃO</span>
            <strong class="scoreboard-points-odometer" id="scoreboardPoints">0</strong>
            <span class="scoreboard-points-unit" id="scoreboardPointsUnit">pontos</span>
          </div>

          <div class="scoreboard-stars" id="scoreboardStars">
            <span class="score-star-item">★</span>
            <span class="score-star-item">★</span>
            <span class="score-star-item">★</span>
            <span class="score-star-item">★</span>
            <span class="score-star-item">★</span>
          </div>

          <div class="scoreboard-actions">
            <button type="button" class="btn scoreboard-next-btn" id="scoreboardNextBtn">
              <span id="scoreboardNextText">Próxima música</span>
              <small class="scoreboard-timer-text" id="scoreboardTimerText">(8s)</small>
            </button>
          </div>
        </div>
      `;
      stage.append(board);
    }
    return board;
  }

  window.showStageScoreboard = function ({ song, singer = 'Convidado', scoreData = null, nextId = null, nextSong = null }) {
    // ONLY show the scoreboard if there was a real scored performance!
    if (!scoreData || typeof scoreData.points !== 'number') {
      return Promise.resolve();
    }

    const stage = document.getElementById('display');
    if (!stage) return Promise.resolve();

    if (cancelActiveScoreboard) cancelActiveScoreboard();
    stage.classList.add('show');
    const board = createScoreboardElements(stage);
    const en = isEnglishUi;
    const previousFocus = document.activeElement;

    const singerName = singer && singer !== 'Palco' ? singer : (en() ? 'Guest' : 'Convidado');
    document.getElementById('scoreboardEyebrow').textContent = en() ? 'SHOW FINISHED' : 'FIM DO SHOW';
    document.getElementById('scoreboardSongTitle').textContent = song?.title || '';
    document.getElementById('scoreboardSingerTag').textContent = `🎤 ${singerName}`;
    document.getElementById('scoreboardPointsLabel').textContent = en() ? 'SCORE' : 'PONTUAÇÃO';
    document.getElementById('scoreboardPointsUnit').textContent = en() ? 'points' : 'pontos';

    const points = Math.max(0, Math.round(scoreData.points || 0));
    const accuracy = Math.max(0, Math.min(100, Number(scoreData.accuracy || 0)));
    const rawStars = scoreData.stars ?? (accuracy >= 45 ? 5 : accuracy >= 36 ? 4 : accuracy >= 27 ? 3 : accuracy >= 18 ? 2 : accuracy >= 9 ? 1 : 0);
    const starCount = Math.max(0, Math.min(5, Math.round(Number(rawStars) || 0)));
    const hitNotes = scoreData.hitNotes || 0;
    const totalNotes = scoreData.totalNotes || 0;

    // Determine Performance Tier based on real pitch scoring
    let tier = 'high'; // 'high' | 'medium' | 'low'
    if (accuracy >= 55 || points >= 50000 || scoreData.gold) {
      tier = 'high';
    } else if (accuracy >= 25 || points >= 20000 || starCount >= 2) {
      tier = 'medium';
    } else {
      tier = 'low';
    }

    const badgeEl = document.getElementById('scoreboardReactionBadge');
    const titleEl = document.getElementById('scoreboardReactionTitle');
    const subEl = document.getElementById('scoreboardReactionSub');
    const starsContainer = document.getElementById('scoreboardStars');
    const starItems = starsContainer.querySelectorAll('.score-star-item');

    // Reset stars
    starItems.forEach(s => s.classList.remove('lit', 'gold'));
    let stopConfetti = () => {};

    if (tier === 'high') {
      badgeEl.className = 'scoreboard-reaction-badge tier-high';
      badgeEl.textContent = en() ? '🌟 PHENOMENAL!' : '🌟 FENÔMENO NO PALCO!';
      titleEl.textContent = en() ? 'LEGENDARY SHOWMAN!' : 'SHOWMAN! HISTÓRICO!';
      subEl.textContent = en() ? `${hitNotes}/${totalNotes} notes hit (${accuracy.toFixed(1)}%)! Standing ovation!` : `${hitNotes}/${totalNotes} notas acertadas (${accuracy.toFixed(1)}%)! A plateia aplaude de pé!`;
      playStageSfx('cheer-huge');
      stopConfetti = launchConfetti(document.getElementById('stageConfettiCanvas'), 5000);
    } else if (tier === 'medium') {
      badgeEl.className = 'scoreboard-reaction-badge tier-medium';
      badgeEl.textContent = en() ? '👏 GREAT JOB!' : '👏 MANDOU MUITO BEM!';
      titleEl.textContent = en() ? 'WONDERFUL PERFORMANCE!' : 'GRANDE APRESENTAÇÃO!';
      subEl.textContent = en() ? `${hitNotes}/${totalNotes} notes hit (${accuracy.toFixed(1)}%)! Great melody!` : `${hitNotes}/${totalNotes} notas acertadas (${accuracy.toFixed(1)}%)! Bela melodia vocal!`;
      playStageSfx('applause-medium');
    } else {
      badgeEl.className = 'scoreboard-reaction-badge tier-low';
      badgeEl.textContent = en() ? '😅 NICE TRY!' : '😅 VALEU A TENTATIVA!';
      titleEl.textContent = en() ? 'COURAGE IS EVERYTHING!' : 'O QUE VALE É A CORAGEM!';
      subEl.textContent = en() ? `${hitNotes}/${totalNotes} notes hit (${accuracy.toFixed(1)}%). Try again next time!` : `${hitNotes}/${totalNotes} notas acertadas (${accuracy.toFixed(1)}%). O importante é se divertir!`;
      playStageSfx('boo-funny');
    }

    // Button label
    const nextBtn = document.getElementById('scoreboardNextBtn');
    const nextText = document.getElementById('scoreboardNextText');
    const timerText = document.getElementById('scoreboardTimerText');

    if (nextSong) {
      nextText.textContent = en() ? `Next: "${nextSong.title}"` : `A Seguir: "${nextSong.title}"`;
    } else {
      nextText.textContent = en() ? 'Continue' : 'Continuar sessão';
    }

    board.hidden = false;
    board.classList.remove('hiding');
    board.classList.add('active');
    try { nextBtn.focus({ preventScroll: true }); } catch {}

    // Animate Odometer counting up
    const pointsEl = document.getElementById('scoreboardPoints');
    const odoDuration = 1800;
    const odoStart = performance.now();
    let starIntervalTriggered = 0;
    let odoAnimId = 0;
    let odoStopped = false;
    const locale = en() ? 'en-US' : 'pt-BR';

    function animateOdo(now) {
      if (odoStopped) return;
      const pTime = now - odoStart;
      const progress = Math.min(1, pTime / odoDuration);
      // Ease out cubic
      const eased = 1 - Math.pow(1 - progress, 3);
      const currentPts = Math.round(eased * points);
      if (pointsEl) pointsEl.textContent = currentPts.toLocaleString(locale);

      // Light stars progressively
      const starThreshold = Math.floor(eased * starCount);
      if (starThreshold > starIntervalTriggered) {
        for (let i = starIntervalTriggered; i < starThreshold; i++) {
          if (starItems[i]) {
            starItems[i].classList.add('lit');
            if (tier === 'high') starItems[i].classList.add('gold');
            playStageSfx('star-ding');
          }
        }
        starIntervalTriggered = starThreshold;
      }

      if (progress < 1) {
        odoAnimId = requestAnimationFrame(animateOdo);
      }
    }
    odoAnimId = requestAnimationFrame(animateOdo);

    // Synchronize score to mobile remotes via API (supports desktop + Android TV bridge)
    try {
      const scorePayload = {
        lastScore: {
          singer: singerName,
          title: song?.title || '',
          points,
          accuracy,
          tier,
          stars: starCount
        }
      };
      if (typeof mobileNative === 'undefined' || !mobileNative || (typeof androidTv !== 'undefined' && androidTv)) {
        const req = typeof api === 'function'
          ? api('/api/remote/state', {
              method: 'POST',
              headers: { 'Content-Type': 'application/json' },
              body: JSON.stringify(scorePayload)
            })
          : fetch('/api/remote/state', {
              method: 'POST',
              headers: { 'Content-Type': 'application/json' },
              body: JSON.stringify(scorePayload)
            });
        void Promise.resolve(req).catch(() => {});
      }
    } catch {}

    return new Promise(resolve => {
      let cleaned = false;
      let hideTimer = 0;
      const keyHandler = e => {
        if (e.key === ' ' || e.key === 'Enter' || e.key === 'Escape') {
          e.preventDefault();
          finishScoreboard();
        }
      };
      const finishScoreboard = () => {
        if (cleaned) return;
        cleaned = true;
        cancelActiveScoreboard = null;
        odoStopped = true;
        if (odoAnimId) cancelAnimationFrame(odoAnimId);
        stopConfetti();
        clearInterval(timer);
        window.removeEventListener('keydown', keyHandler, true);
        board.classList.add('hiding');
        hideTimer = setTimeout(() => {
          if (cancelActiveScoreboard) { resolve(); return; }
          board.hidden = true;
          board.classList.remove('active', 'hiding');
          try { previousFocus?.focus?.({ preventScroll: true }); } catch {}
          resolve();
        }, 350);
      };
      cancelActiveScoreboard = () => {
        clearTimeout(hideTimer);
        finishScoreboard();
      };

      nextBtn.onclick = finishScoreboard;
      board.onclick = e => { if (e.target === board) finishScoreboard(); };
      window.addEventListener('keydown', keyHandler, true);

      // 8 seconds countdown timer
      let remaining = 8;
      timerText.textContent = `(${remaining}s)`;
      const timer = setInterval(() => {
        remaining--;
        if (timerText) timerText.textContent = `(${remaining}s)`;
        if (remaining <= 0) {
          finishScoreboard();
        }
      }, 1000);
    });
  };

  window.VoxStageSfx = { play: playStageSfx };
})();
