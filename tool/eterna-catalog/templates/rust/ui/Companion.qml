import QtQuick
import Eterna.Ui 3.0 as Shared

// @NAME@ in the panel's column. `plugin` is the service (src/main.rs): plugin.call(method,
// params, done) and plugin.event(name, data). Save a QML file and the shell reloads it; save
// a Rust file and `eterna-plugin dev` rebuilds the service first.
Item {
    id: root

    required property var plugin
    required property Shared.Style style
    property bool keyboardHeld: false
    signal keyboardRequested()
    signal keyboardReleased()

    readonly property real unit: style.unit
    property string greeting: ""
    property int ticks: 0

    function ask(): void {
        plugin.call("hello", {}, (error, result) => root.greeting = error || result.greeting);
    }
    Connections {
        target: root.plugin
        function onStarted() { root.ask(); }
        function onEvent(name, data) { if (name === "tick") root.ticks = data.count; }
    }
    Component.onCompleted: if (plugin.available) ask()

    Column {
        anchors.fill: parent
        anchors.margins: root.style.space("panelPadding") * root.unit
        spacing: 8 * root.unit

        Shared.Label { style: root.style; role: "title"; text: "@NAME@" }
        Shared.Label {
            width: parent.width
            wrapMode: Text.Wrap
            style: root.style
            role: "secondary"
            color: root.style.theme.subtle
            text: !root.plugin.available ? "The service is starting…" : root.greeting
        }
        Shared.Label {
            style: root.style
            role: "label"
            color: root.style.theme.muted
            text: root.ticks + " ticks from the service"
        }
    }
}
