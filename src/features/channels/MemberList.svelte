<script>
  import { app } from "../../stores/app.svelte.js";
  import { members, roles } from "../../data/mock.js";
  import { groupMembers, windowSlice } from "./memberGrouping.js";

  const ROW_HEIGHT = 40;
  const CONTAINER_HEIGHT = 480;

  let scrollTop = $state(0);

  const groups = $derived(groupMembers(members, roles));

  function handleScroll(e) {
    scrollTop = e.target.scrollTop;
  }
</script>

<aside
  class="member-list"
  class:member-list-competition={app.competitionMode}
  on:scroll={handleScroll}
>
  {#each groups as group (group.id)}
    <div class="member-group">
      <div class="member-group-header">
        <span class="member-group-label">{group.label}</span>
        <span class="member-group-count">
          {group.online.length} en línea · {group.offline.length} desconectados
        </span>
      </div>

      {#each
        [
          { list: group.online, online: true },
          { list: group.offline, online: false },
        ] as sub
      }
        {#if sub.list.length > 0}
          {@const win = windowSlice(sub.list, scrollTop, CONTAINER_HEIGHT, ROW_HEIGHT)}
          <div
            class="member-sublist"
            style={win.windowed ? `height:${win.totalHeight}px; position:relative;` : ""}
          >
            <div
              style={
                win.windowed ? `position:absolute; top:${win.offsetTop}px; left:0; right:0;` : ""
              }
            >
              {#each win.items as member (member.id)}
                <div class="member-row" class:member-row-offline={!sub.online}>
                  <div class="member-avatar-wrap">
                    <div class="member-avatar" style="color:var(--{member.color || 'on-surface'})">
                      {member.initials}
                    </div>
                    <div class="member-status-dot" class:member-status-online={sub.online}></div>
                  </div>
                  <span class="member-name">{member.name}</span>
                </div>
              {/each}
            </div>
          </div>
        {/if}
      {/each}
    </div>
  {/each}
</aside>

<style>
  .member-list {
    width: 240px;
    flex-shrink: 0;
    background: var(--surface-low);
    overflow-y: auto;
    padding: 16px 8px;
    display: flex;
    flex-direction: column;
    gap: 20px;
    border-left: 1px solid rgba(59, 74, 68, 0.1);
  }
  .member-list::-webkit-scrollbar {
    display: none;
  }

  .member-group-header {
    padding: 0 8px 8px;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .member-group-label {
    font-family: var(--font-label);
    font-size: 10px;
    font-weight: 700;
    color: var(--on-surface-variant);
    text-transform: uppercase;
    letter-spacing: 0.15em;
    opacity: 0.7;
  }
  .member-list-competition .member-group-label {
    color: var(--error);
  }
  .member-group-count {
    font-family: var(--font-label);
    font-size: 9px;
    color: var(--on-surface-variant);
    opacity: 0.5;
  }

  .member-row {
    display: flex;
    align-items: center;
    gap: 8px;
    height: 40px;
    padding: 0 8px;
    border-radius: 2px;
  }
  .member-row:hover {
    background: var(--surface-high);
  }
  .member-row-offline {
    opacity: 0.4;
  }

  .member-avatar-wrap {
    position: relative;
    flex-shrink: 0;
  }
  .member-avatar {
    width: 28px;
    height: 28px;
    background: var(--surface-highest);
    display: flex;
    align-items: center;
    justify-content: center;
    font-size: 10px;
    font-weight: 700;
  }
  .member-status-dot {
    position: absolute;
    bottom: -2px;
    right: -2px;
    width: 9px;
    height: 9px;
    border-radius: 50%;
    background: var(--outline);
    border: 1.5px solid var(--surface-low);
  }
  .member-status-online {
    background: var(--primary);
  }
  .member-list-competition .member-status-online {
    background: var(--error);
  }

  .member-name {
    font-size: 13px;
    color: var(--on-surface);
    font-family: var(--font-body);
  }
</style>
