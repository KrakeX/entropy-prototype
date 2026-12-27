<script>
  import { app, closeSettings } from "../../stores/app.svelte.js";
  import SettingsSidebar from "./SettingsSidebar.svelte";
  import AccountPanel from "./panels/AccountPanel.svelte";
  import AudioPanel from "./panels/AudioPanel.svelte";
  import AppearancePanel from "./panels/AppearancePanel.svelte";

  let activeCategory = $state("account");

  function handleKeydown(e) {
    if (e.key === "Escape") closeSettings();
  }
</script>

<svelte:window on:keydown={app.settingsOpen ? handleKeydown : undefined} />

{#if app.settingsOpen}
  <div class="settings-overlay" class:settings-overlay-competition={app.competitionMode}>
    <div class="settings-shell">
      <div class="settings-header">
        <h2 class="settings-title">Configuración</h2>
        <button class="icon-btn" on:click={closeSettings}>
          <span class="material-symbols-outlined">close</span>
        </button>
      </div>
      <div class="settings-body">
        <SettingsSidebar bind:activeCategory />
        <div class="settings-content">
          {#if activeCategory === "account"}
            <AccountPanel />
          {:else if activeCategory === "audio"}
            <AudioPanel />
          {:else if activeCategory === "appearance"}
            <AppearancePanel />
          {/if}
        </div>
      </div>
    </div>
  </div>
{/if}

<style>
  .settings-overlay {
    position: fixed;
    inset: 0;
    z-index: 100;
    background: rgba(0, 0, 0, 0.6);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .settings-shell {
    width: min(800px, 90vw);
    height: min(560px, 85vh);
    background: var(--surface);
    display: flex;
    flex-direction: column;
    overflow: hidden;
    box-shadow: 0 8px 32px rgba(0, 0, 0, 0.4);
  }
  .settings-header {
    height: 56px;
    flex-shrink: 0;
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 0 20px;
    background: var(--surface-low);
    border-bottom: 1px solid rgba(59, 74, 68, 0.1);
  }
  .settings-title {
    font-family: var(--font-headline);
    font-size: 16px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: -0.01em;
    color: var(--on-surface);
  }
  .settings-overlay-competition .settings-title {
    color: var(--error);
  }
  .settings-body {
    flex: 1;
    display: flex;
    overflow: hidden;
  }
  .settings-content {
    flex: 1;
    overflow-y: auto;
    padding: 24px;
  }
</style>
