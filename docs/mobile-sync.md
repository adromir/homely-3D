# Mobile App Groundriss-Sync Specification (FR-30)

Homely 3D includes an opt-in local HTTP/REST endpoint on **Port `8089`** for receiving LiDAR / ARCore room scans from a companion mobile app and instantiating them directly as a new building level.

---

## 1. Security & Pairing Flow

- **Disabled by default:** The server does not listen until the user explicitly clicks **Start Server (Port 8089)** in the **📱 Scan** dialog.
- **Bearer Token:** Each server start generates a fresh pairing token (`H3D-XXXXXXXXXXXX`).
- **QR Code URI:** The UI renders a QR code encoding:

```text
homely3d://pair?host=<LAN_IP>&port=8089&token=<BEARER_TOKEN>
```

Mobile clients should scan this QR code to extract `host`, `port`, and `token`.

---

## 2. HTTP Endpoints

Base URL: `http://<LAN_IP>:8089`

### `GET /api/health`

Unauthenticated liveness check.

- **Response (`200 OK`):**

```json
{"status":"ok"}
```

### `POST /api/scan`

Submits a scanned floorplan to be created as a new level in the active Homely 3D project.

- **Required Headers:**
  - `Authorization: Bearer <BEARER_TOKEN>`
  - `Content-Type: application/json`

- **Request Body Schema (`MobileScanPayload`):**

| Field | Type | Required | Default | Description |
| :--- | :--- | :--- | :--- | :--- |
| `level_name` | `string` | Yes | `"Mobile Scan N"` (if empty) | Display name for the newly created level |
| `height` | `number` | No | `2.5` | Ceiling/wall height in **meters** (clamped to `1.8..6.0`) |
| `walls` | `MobileScanWall[]` | Yes | — | Array of 2-point wall segments |

**`MobileScanWall` object:**

| Field | Type | Required | Default | Description |
| :--- | :--- | :--- | :--- | :--- |
| `x0` | `number` | Yes | — | Start X coordinate in **meters** |
| `y0` | `number` | Yes | — | Start Y coordinate in **meters** |
| `x1` | `number` | Yes | — | End X coordinate in **meters** |
| `y1` | `number` | Yes | — | End Y coordinate in **meters** |
| `thickness` | `number` | No | `0.20` | Wall thickness in **meters** (clamped to `0.05..0.8`) |

- **Coordinate Convention:**
  - `1.0` = `1.0 meter`
  - 2D plan plane `(X, Y)` with non-negative coordinates recommended (matching Homely 3D's top-left `(0, 0)` origin).
  - Closed rooms should repeat the starting corner `(x0, y0)` as the last wall's `(x1, y1)` so automatic room detection detects the enclosed polygon immediately.

---

## 3. Example Request (`curl`)

```bash
curl -X POST http://192.168.1.100:8089/api/scan \
  -H "Authorization: Bearer H3D-0123456789AB" \
  -H "Content-Type: application/json" \
  -d '{
    "level_name": "Living Room Scan",
    "height": 2.6,
    "walls": [
      { "x0": 1.0, "y0": 1.0, "x1": 6.0, "y1": 1.0, "thickness": 0.24 },
      { "x0": 6.0, "y0": 1.0, "x1": 6.0, "y1": 5.0, "thickness": 0.24 },
      { "x0": 6.0, "y0": 5.0, "x1": 1.0, "y1": 5.0, "thickness": 0.24 },
      { "x0": 1.0, "y0": 5.0, "x1": 1.0, "y1": 1.0, "thickness": 0.24 }
    ]
  }'
```

---

## 4. Responses

| Status | Body | Meaning |
| :--- | :--- | :--- |
| `200 OK` | `{"accepted":true}` | Payload queued and instantiated as a new level in the live editor |
| `400 Bad Request` | `Invalid JSON: ...` | Malformed JSON or missing required fields |
| `401 Unauthorized` | `Unauthorized` | Missing or mismatched `Authorization: Bearer <token>` header |
| `404 Not Found` | `Not Found` | Unknown route or HTTP method |
