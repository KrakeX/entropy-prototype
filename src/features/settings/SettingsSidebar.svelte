<script>
  import { app } from "../../stores/app.svelte.js";

  let { activeCategory = $bindable("account") } = $props();

  const categories = [
    { id: "account", label: "Cuenta", icon: "person" },
    { id: "audio", label: "Audio", icon: "mic" },
    { id: "appearance", label: "Apariencia", icon: "palette" },
  ];
</script>

<aside class="settings-sidebar" class:settings-sidebar-competition={app.competitionMode}>
  {#each categories as cat}
    <button
      class="settings-category"
      class:settings-category-active={activeCategory === cat.id}
      on:click={() => (activeCategory = cat.id)}
    >
      <span class="material-symbols-outlined" style="font-size:18px">{cat.icon}</span>
      <span>{cat.label}</span>
    </button>
  {/each}
</aside>

<style>
  .settings-sidebar {
    width: 220px;
    flex-shrink: 0;
    background: var(--surface-low);
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 16px 8px;
  }
  .settings-category {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 10px 12px;
    background: none;
    border: none;
    cursor: pointer;
    color: var(--on-surface-variant);
    opacity: 0.7;
    transition: all 0.15s;
    text-align: left;
    font-size: 14px;
    font-family: var(--font-body);
  }
  .settings-category:hover {
    background: var(--surface-high);
    opacity: 1;
  }
  .settings-category-active {
    background: var(--surface-high);
    color: var(--primary-container);
    border-left: 2px solid var(--primary-container);
    opacity: 1;
    font-weight: 700;
  }
  .settings-sidebar-competition .settings-category-active {
    color: var(--error);
    border-left-color: var(--error);
  }
</style>
