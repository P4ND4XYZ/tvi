# 日本語ラベルのMermaid図

```mermaid
flowchart TD
A[開始] --> B[完了]
```

## シーケンス図

```mermaid
sequenceDiagram
participant A as 利用者
participant B as サーバー
A->>B: 要求
```

## ER図

```mermaid
erDiagram
CUSTOMER ||--o{ ORDER : "購入"
CUSTOMER["顧客"]
ORDER["注文"]
```

## クラス図

```mermaid
classDiagram
class A["利用者"]
class B["注文"]
A --> B
```
