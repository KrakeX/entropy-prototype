import { textChannels } from "../data/mock.js";
import { invoke } from "../utils/tauri.js";
import { refresh as refreshConnection } from "./connection.svelte.js";
import { resetVoiceState } from "./voiceJoin.svelte.js";

export const app = $state({
  currentView: "welcome", // 'welcome' | 'channel'
  currentServer: null,
  competitionMode: false,
  addServerPanel: false, // en welcome, mostrar panel add server
  selectedChannel: { id: "t1", name: "general", type: "text" },
  addServerTab: "public",
  memberPanelOpen: true,
  settingsOpen: false,
  error: null, // error del backend al salir del servidor
});

export function enterServer(server) {
  app.currentServer = server;
  app.currentView = "channel";
  app.selectedChannel = textChannels[0];
  app.addServerPanel = false;
}

/**
 * Sale del servidor: desconecta del nodo (`disconnect`, que también corta la
 * voz). Se vuelve igual a la bienvenida; un error del backend se muestra.
 */
export async function goBack() {
  app.error = null;
  try {
    await invoke("disconnect", {}, null);
  } catch (e) {
    app.error = e?.message ?? String(e);
  }
  resetVoiceState();
  app.currentView = "welcome";
  app.currentServer = null;
  await refreshConnection();
}

export function toggleCompetition() {
  app.competitionMode = !app.competitionMode;
}

export function toggleMemberPanel() {
  app.memberPanelOpen = !app.memberPanelOpen;
}

export function openSettings() {
  app.settingsOpen = true;
}

export function closeSettings() {
  app.settingsOpen = false;
}
