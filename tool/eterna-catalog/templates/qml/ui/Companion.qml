import QtQuick
import Eterna.Ui 3.0 as Shared

// @NAME@ in the panel's column. The shell sets `plugin` and `style`; see
// docs/plugins/getting-started.md in Eterna for what a companion may use.
Item {
    id: root

    required property var plugin
    required property Shared.Style style
    property bool keyboardHeld: false
    signal keyboardRequested()
    signal keyboardReleased()

    readonly property real unit: style.unit
    property int clicks: 0

    Column {
        anchors.fill: parent
        anchors.margins: root.style.space("panelPadding") * root.unit
        spacing: 8 * root.unit

        Shared.Label {
            style: root.style
            role: "title"
            text: "@NAME@"
        }
        Shared.Label {
            width: parent.width
            wrapMode: Text.Wrap
            style: root.style
            role: "secondary"
            color: root.style.theme.subtle
            text: "Edit ui/Companion.qml and save: the shell reloads it."
        }
        Shared.Button {
            style: root.style
            text: root.clicks === 0 ? "Press me" : "Pressed " + root.clicks + " times"
            onActivated: root.clicks += 1
        }
    }
}
