<script lang="ts">
    import type { Team, User, ApiKey } from '#lib/types';

    interface Props {
        teams: Team[];
        users: User[];
        apiKeys: ApiKey[];
        selectedTeams: string[];
        selectedUsers: string[];
        selectedKeys: string[];
        onTeamsChange: (ids: string[]) => void;
        onUsersChange: (ids: string[]) => void;
        onKeysChange: (ids: string[]) => void;
    }

    let { teams, users, apiKeys, selectedTeams, selectedUsers, selectedKeys, onTeamsChange, onUsersChange, onKeysChange }: Props = $props();

    function toggleTeam(id: string) {
        if (selectedTeams.includes(id)) {
            onTeamsChange(selectedTeams.filter((t) => t !== id));
        } else {
            onTeamsChange([...selectedTeams, id]);
        }
    }

    function toggleUser(id: string) {
        if (selectedUsers.includes(id)) {
            onUsersChange(selectedUsers.filter((u) => u !== id));
        } else {
            onUsersChange([...selectedUsers, id]);
        }
    }

    function toggleKey(id: string) {
        if (selectedKeys.includes(id)) {
            onKeysChange(selectedKeys.filter((k) => k !== id));
        } else {
            onKeysChange([...selectedKeys, id]);
        }
    }
</script>

<div class="grid grid-cols-3 gap-4">
    <div>
        <div class="block text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)] mb-2">
            Teams
        </div>
        <div class="max-h-32 overflow-y-auto border border-[var(--outline-variant)] rounded-lg p-2 space-y-1">
            {#each teams as team}
                <label class="flex items-center gap-2 text-sm text-[var(--on-surface)]">
                    <input
                        type="checkbox"
                        checked={selectedTeams.includes(team.id)}
                        onchange={() => toggleTeam(team.id)}
                    />
                    {team.name}
                </label>
            {/each}
        </div>
    </div>
    <div>
        <div class="block text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)] mb-2">
            Users
        </div>
        <div class="max-h-32 overflow-y-auto border border-[var(--outline-variant)] rounded-lg p-2 space-y-1">
            {#each users as user}
                <label class="flex items-center gap-2 text-sm text-[var(--on-surface)]">
                    <input
                        type="checkbox"
                        checked={selectedUsers.includes(user.id)}
                        onchange={() => toggleUser(user.id)}
                    />
                    {user.email}
                </label>
            {/each}
        </div>
    </div>
    <div>
        <div class="block text-xs font-medium uppercase tracking-wider text-[var(--on-surface-variant)] mb-2">
            Virtual API Keys
        </div>
        <div class="max-h-32 overflow-y-auto border border-[var(--outline-variant)] rounded-lg p-2 space-y-1">
            {#each apiKeys as key}
                <label class="flex items-center gap-2 text-sm text-[var(--on-surface)]">
                    <input
                        type="checkbox"
                        checked={selectedKeys.includes(key.id)}
                        onchange={() => toggleKey(key.id)}
                    />
                    {key.name ?? key.id.slice(0, 8)}
                </label>
            {/each}
        </div>
    </div>
</div>