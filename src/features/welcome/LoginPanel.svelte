<script>
  import { session, login, register, DEFAULT_BFF_URL } from "../../stores/session.svelte.js";

  let mode = $state("login"); // 'login' | 'register'
  let bffUrl = $state(DEFAULT_BFF_URL);
  let username = $state("");
  let password = $state("");

  async function submit(event) {
    event.preventDefault();
    if (!username.trim() || !password) return;
    const action = mode === "login" ? login : register;
    await action(bffUrl.trim(), username.trim(), password);
    password = "";
  }
</script>

<div class="login-wrap">
  <form class="login-card" onsubmit={submit}>
    <h1 class="login-title">{mode === "login" ? "Iniciar sesión" : "Crear cuenta"}</h1>
    <p class="login-description">
      Solo usuario y contraseña. Entropy nunca pide documentos de identidad ni datos biométricos.
    </p>

    <label class="form-label" for="bff">Servidor de cuentas (BFF)</label>
    <div class="input-wrap">
      <input id="bff" class="form-input" type="text" bind:value={bffUrl} />
      <div class="input-underline"></div>
    </div>

    <label class="form-label" for="user">Usuario</label>
    <div class="input-wrap">
      <input
        id="user"
        class="form-input"
        type="text"
        autocomplete="username"
        placeholder="3 a 32 caracteres: letras, números, _ o -"
        bind:value={username}
      />
      <div class="input-underline"></div>
    </div>

    <label class="form-label" for="pass">Contraseña</label>
    <div class="input-wrap">
      <input
        id="pass"
        class="form-input"
        type="password"
        autocomplete={mode === "login" ? "current-password" : "new-password"}
        placeholder="Mínimo 8 caracteres"
        bind:value={password}
      />
      <div class="input-underline"></div>
    </div>

    {#if session.error}
      <div class="connect-error">
        <span class="material-symbols-outlined" style="font-size:16px">error</span>
        <span>{session.error}</span>
      </div>
    {/if}

    <button class="connect-btn-full" type="submit" disabled={session.busy}>
      {#if session.busy}PROCESANDO...{:else if mode === "login"}ENTRAR{:else}CREAR CUENTA{/if}
    </button>

    <button
      class="switch-mode"
      type="button"
      onclick={() => {
        mode = mode === "login" ? "register" : "login";
        session.error = "";
      }}
    >
      {mode === "login" ? "¿No tienes cuenta? Crear una" : "¿Ya tienes cuenta? Iniciar sesión"}
    </button>

    <div class="info-banner">
      <span class="material-symbols-outlined info-icon" style="font-variation-settings:'FILL' 1">
        shield
      </span>
      <p class="info-banner-text">
        Al iniciar sesión este dispositivo genera sus claves de cifrado. La clave privada nunca sale
        del equipo.
      </p>
    </div>
  </form>
</div>

<style>
  .login-wrap {
    flex: 1;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 32px;
    overflow: auto;
  }
  .login-card {
    width: 100%;
    max-width: 440px;
    display: flex;
    flex-direction: column;
    gap: 10px;
    background: var(--surface-low);
    padding: 32px;
  }
  .login-title {
    font-family: var(--font-headline);
    font-size: 24px;
    font-weight: 900;
    color: var(--on-surface);
    text-transform: uppercase;
    letter-spacing: 0.05em;
  }
  .login-description {
    font-size: 13px;
    color: var(--on-surface-variant);
    margin-bottom: 12px;
  }
  .form-label {
    font-family: var(--font-label);
    font-size: 10px;
    text-transform: uppercase;
    letter-spacing: 0.15em;
    color: var(--on-surface-variant);
    margin-top: 6px;
  }
  .input-wrap {
    position: relative;
  }
  .form-input {
    width: 100%;
    background: var(--surface-highest);
    border: none;
    padding: 14px 16px;
    font-family: var(--font-label);
    color: var(--primary);
    font-size: 13px;
    outline: none;
  }
  .form-input::placeholder {
    color: var(--on-surface-variant);
    opacity: 0.4;
  }
  .input-underline {
    position: absolute;
    bottom: 0;
    left: 0;
    right: 0;
    height: 2px;
    background: var(--secondary-container);
  }
  .connect-error {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 12px 16px;
    background: rgba(179, 38, 30, 0.1);
    border: 1px solid rgba(179, 38, 30, 0.3);
    font-family: var(--font-label);
    font-size: 11px;
    color: var(--error);
  }
  .connect-btn-full {
    margin-top: 12px;
    width: 100%;
    padding: 18px;
    background: var(--primary-container);
    color: var(--on-primary);
    border: none;
    cursor: pointer;
    font-family: var(--font-headline);
    font-size: 16px;
    font-weight: 900;
    letter-spacing: 0.15em;
    text-transform: uppercase;
  }
  .connect-btn-full:hover:not(:disabled) {
    background: var(--primary);
  }
  .connect-btn-full:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }
  .switch-mode {
    background: none;
    border: none;
    color: var(--primary);
    font-family: var(--font-label);
    font-size: 11px;
    cursor: pointer;
    padding: 6px;
  }
  .info-banner {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 14px;
    margin-top: 8px;
    background: rgba(70, 241, 197, 0.05);
    border: 1px solid rgba(70, 241, 197, 0.1);
  }
  .info-icon {
    color: var(--primary);
  }
  .info-banner-text {
    font-family: var(--font-label);
    font-size: 11px;
    color: var(--primary-fixed);
    line-height: 1.6;
  }
</style>
