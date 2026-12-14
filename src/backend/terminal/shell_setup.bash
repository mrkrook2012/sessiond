bind '"\e[1;5C": forward-word'
bind '"\e[1;5D": backward-word'
bind '"\e[1;3C": forward-word'
bind '"\e[1;3D": backward-word'
bind '"\e[3;5~": kill-word'
bind '"\e[3~": delete-char'
bind '"\e[H": beginning-of-line'
bind '"\e[F": end-of-line'
bind '"\eOH": beginning-of-line'
bind '"\eOF": end-of-line'
__osc133_command_start() {
    case "$BASH_COMMAND" in
        __osc133_*|printf*|local*|trap*|PROMPT_COMMAND*)
            return
            ;;
    esac

    printf '\033]133;P;%s\007' "$PWD"
    printf '\033]133;C;%s\007' "$BASH_COMMAND"
}
__osc133_track() { __osc133_tracking=1; }
__osc133_launch() { printf '\033]133;L;%s\007' "$1"; }
__osc133_prompt() {
    local status=$?
    if [ -n "$__osc133_tracking" ]; then
        unset __osc133_tracking
        printf '\033]133;T;%s\007' "$status"
    fi
    printf '\033]133;A\007'
}
trap '__osc133_command_start' DEBUG
PROMPT_COMMAND="__osc133_prompt${PROMPT_COMMAND:+;$PROMPT_COMMAND}"
clear
