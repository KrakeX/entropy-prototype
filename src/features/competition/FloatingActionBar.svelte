<script>
  // Botones de acción del modo competición: muestran el estado que devolvió el backend.
  import {
    voiceJoin,
    leaveVoiceChannel,
    toggleMute,
    toggleDeafen,
  } from "../../stores/voiceJoin.svelte.js";
</script>

<div class="floating-bar">
  <button
    class="float-btn float-btn-danger"
    aria-pressed={voiceJoin.micMuted}
    on:click={toggleMute}
  >
    <span class="material-symbols-outlined">{voiceJoin.micMuted ? "mic_off" : "mic"}</span>
    <span>MUTE</span>
  </button>
  <div class="float-divider"></div>
  <button class="float-btn" aria-pressed={voiceJoin.deafened} on:click={toggleDeafen}>
    <span class="material-symbols-outlined">
      {voiceJoin.deafened ? "hearing_disabled" : "hearing"}
    </span>
    <span>DEAFEN</span>
  </button>
  <div class="float-divider"></div>
  <button
    class="float-btn float-btn-disconnect"
    disabled={voiceJoin.status !== "joined"}
    title="Salir del canal de voz"
    on:click={leaveVoiceChannel}
  >
    <span class="material-symbols-outlined">call_end</span>
    <span>DISCONNECT</span>
  </button>
  {#if voiceJoin.controlError}
    <span class="float-error" role="alert">{voiceJoin.controlError}</span>
  {/if}
</div>

<style>
  .floating-bar {
    position: absolute;
    bottom: 32px;
    left: 50%;
    transform: translateX(-50%);
    display: flex;
    align-items: center;
    gap: 16px;
    background: rgba(42, 41, 47, 0.9);
    backdrop-filter: blur(12px);
    padding: 12px 24px;
    border: 1px solid rgba(255, 180, 171, 0.2);
    box-shadow: 0 0 20px rgba(255, 180, 171, 0.1);
  }
  .float-btn {
    display: flex;
    align-items: center;
    gap: 8px;
    background: none;
    border: none;
    cursor: pointer;
    font-family: var(--font-label);
    font-size: 11px;
    font-weight: 700;
    color: var(--on-surface);
    text-transform: uppercase;
    padding: 8px 16px;
    transition: background 0.15s;
  }
  .float-btn:hover {
    background: rgba(255, 255, 255, 0.05);
  }
  .float-btn-danger {
    color: var(--error);
  }
  .float-btn-danger:hover {
    background: rgba(255, 180, 171, 0.1);
  }
  .float-btn-disconnect {
    color: #ff5252;
  }
  .float-btn-disconnect:hover {
    background: rgba(255, 82, 82, 0.1);
  }
  .float-btn:disabled {
    opacity: 0.4;
    cursor: default;
  }
  .float-error {
    font-family: var(--font-label);
    font-size: 10px;
    color: var(--error);
  }
  .float-divider {
    width: 1px;
    height: 24px;
    background: rgba(59, 74, 68, 0.3);
  }
</style>
